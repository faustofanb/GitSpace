//! 空间总览 Bento 卡片网格、活动抽屉与胶囊快照构建。

use super::*;

/// 按总仓库数与视口最大列数均分 Bento 行数，避免 `4 + 1` 孤卡错位并呈现自然大小节奏变化。
pub(super) fn bento_row_counts(count: usize, max_cols: usize) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    if max_cols <= 1 || count <= max_cols {
        return vec![count];
    }
    let rows = count.div_ceil(max_cols);
    let base = count / rows;
    let rem = count % rows;
    (0..rows)
        .map(|r| if r < rem { base + 1 } else { base })
        .collect()
}

/// 将文档/需求原始状态映射为清晰的中文标签与语义色调，未知值保留原文。
pub(super) fn doc_state_meta(raw: &str) -> (&str, shell::Tone) {
    let label = gitspace_domain::documents::requirement_state_label(raw);
    let tone = match raw {
        "done" => shell::Tone::Success,
        "review" => shell::Tone::Warning,
        "active" | "in_progress" | "知识" => shell::Tone::Primary,
        _ => shell::Tone::Neutral,
    };
    (label, tone)
}

/// 解析概览页仓库卡片的分支标签，跳过空串与纯空白后再回退。
pub(super) fn resolve_overview_branch_label(
    active: Option<&str>,
    primary_choice: Option<&str>,
    cicd_branch: Option<&str>,
) -> String {
    [active, primary_choice, cicd_branch]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| "点击进入 Git".into())
}

/// 概览页统一高质感 Bento 卡片容器（随表面材质切换釉面/碑刻/云岚/宣纸底色、角饰与投影）。
fn overview_card(cx: &App) -> Div {
    let t = cx.theme();
    let style = crate::themes::active_style(cx);
    let ornaments = crate::themes::ornaments_enabled(cx);
    let show_corners = ornaments && style.surface == crate::themes::ThemeSurfaceStyle::Engraved;
    let show_lacquer_bar = ornaments && style.surface == crate::themes::ThemeSurfaceStyle::Lacquer;
    v_flex()
        .relative()
        .overflow_hidden()
        .rounded(px(10.))
        .border_1()
        .border_color(crate::themes::elevated_border(cx))
        .bg(shell::card_surface_bg(cx))
        .shadow(shell::card_shadow(cx))
        .when(show_lacquer_bar, |c| {
            c.child(
                div().w_full().px_3().pt(px(1.)).flex_shrink_0().child(
                    div()
                        .w_full()
                        .h(px(2.))
                        .rounded_full()
                        .bg(t.primary.opacity(0.85)),
                ),
            )
        })
        .when(show_corners, |c| {
            c.child(shell::corner_ornaments(t.primary))
        })
}

/// 柔和渐变微底与细描边的图标徽章，用于卡片头部、工作区主标与仓库标识。
fn icon_badge(
    glyph: &'static str,
    accent: Hsla,
    size_px: f32,
    icon_px: f32,
    radius_px: f32,
    dark: bool,
    popover: Hsla,
) -> Div {
    let top = shell::mix_hsla(popover, accent, if dark { 0.24 } else { 0.14 });
    let bottom = shell::mix_hsla(popover, accent, if dark { 0.12 } else { 0.06 });
    div()
        .size(px(size_px))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius_px))
        .border_1()
        .border_color(accent.opacity(if dark { 0.34 } else { 0.22 }))
        .bg(linear_gradient(
            135.,
            linear_color_stop(top, 0.0),
            linear_color_stop(bottom, 1.0),
        ))
        .child(shell::icon(glyph).size(px(icon_px)).text_color(accent))
}

impl WorkspacePreview {
    /// 构建顶部灵动状态胶囊使用的轻量只读状态快照。
    pub(in crate::preview) fn island_snapshot(&self, cx: &App) -> IslandSnapshot {
        let workspace = self
            .workspace_root_path()
            .map(short_name)
            .unwrap_or_default();
        let context = if let Some(p) = &self.git {
            crate::repositories::head(&p.snapshot.head)
        } else if let Some(prof) = &self.session.profile {
            format!("{} 仓", prof.repositories.len())
        } else {
            String::new()
        };
        let (cicd_running, cicd_stage, cicd_done, cicd_total) = self
            .ops
            .as_ref()
            .map(|o| {
                let c = &o.cicd;
                if !c.running {
                    return (false, None, 0, 0);
                }
                let total = c.live_targets.len();
                let done = c
                    .live_targets
                    .iter()
                    .filter(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Passed | TargetStage::Failed | TargetStage::Skipped
                        )
                    })
                    .count();
                let stage = c
                    .live_targets
                    .iter()
                    .find(|r| {
                        matches!(
                            r.stage,
                            TargetStage::Preflight
                                | TargetStage::Building
                                | TargetStage::Verifying
                                | TargetStage::Uploading
                                | TargetStage::Deploying
                        )
                    })
                    .map(|r| format!("{} · {}", r.stage.label(), r.label));
                (true, stage, done, total)
            })
            .unwrap_or((false, None, 0, 0));
        let active_task = self
            .tasks
            .write_label()
            .map(ToOwned::to_owned)
            .or_else(|| self.running_ai_commit_label())
            .or_else(|| {
                self.tasks
                    .loading_label_for(&[
                        Lane::GitRepo,
                        Lane::GitPageMore,
                        Lane::GitLocate,
                        Lane::GitCommit,
                        Lane::GitDiff,
                        Lane::GitBlame,
                        Lane::GitSearch,
                        Lane::GitTree,
                        Lane::GitFile,
                        Lane::GitCopy,
                        Lane::Work,
                        Lane::Documents,
                        Lane::Ops,
                        Lane::Mcp,
                        Lane::Policy,
                        Lane::Scan,
                        Lane::OpsDetail,
                    ])
                    .map(ToOwned::to_owned)
            });
        let _ = cx;
        IslandSnapshot {
            workspace,
            context,
            cicd_running,
            cicd_stage,
            cicd_done,
            cicd_total,
            active_task,
            bg_running: self.running_bg_count(),
            pending_approvals: self.pending_approvals_count(),
            has_error: self.error.is_some(),
        }
    }

    /// 供全局命令中心读取当前工作区的仓库列表、CI/CD 环境与 Git 快捷状态。
    pub(in crate::preview) fn append_workspace_commands(&self, out: &mut Vec<CommandEntry>) {
        if let Some(prof) = &self.session.profile {
            for co in &prof.repositories {
                let name = self.repo_display_name(&co.relative_path);
                let rel = co.relative_path.display().to_string();
                let cwd = prof.workspace.root.path.join(&co.relative_path);
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("Git · {name}"),
                    subtitle: rel.clone(),
                    icon: "folder-git-2",
                    shortcut: "",
                    keywords: format!("repo git {name} {rel}"),
                    action: CommandAction::OpenRepoGit(co.clone()),
                });
                out.push(CommandEntry {
                    group: "当前工作区仓库",
                    label: format!("命令 · {name}"),
                    subtitle: rel.clone(),
                    icon: "terminal",
                    shortcut: "",
                    keywords: format!("ops cmd command {name} {rel}"),
                    action: CommandAction::OpenRepoOps { rel, cwd },
                });
            }
        }
        if let Some(ops) = &self.ops {
            for (idx, env) in ops.cicd.config.environments.iter().enumerate() {
                out.push(CommandEntry {
                    group: "CI/CD 环境",
                    label: format!("CI/CD · {}", env.name),
                    subtitle: if env.production {
                        "正式环境".into()
                    } else {
                        "测试 / 预发环境".into()
                    },
                    icon: "rocket",
                    shortcut: "",
                    keywords: format!("cicd deploy pipeline {}", env.name),
                    action: CommandAction::OpenCicd(Some(idx)),
                });
            }
        }
        out.push(CommandEntry {
            group: "需求工作台",
            label: "新建需求".into(),
            subtitle: "创建隔离需求文档或发起立项".into(),
            icon: "plus",
            shortcut: "n",
            keywords: "new requirement create 新建需求".into(),
            action: CommandAction::NewRequirement,
        });
        out.push(CommandEntry {
            group: "需求工作台",
            label: "打开待分诊队列".into(),
            subtitle: "查看待审 AI 草案、未立项需求与未建档活跃工作树".into(),
            icon: "inbox",
            shortcut: "",
            keywords: "triage requirements queue 待分诊 需求".into(),
            action: CommandAction::OpenWorkTriage,
        });
        if let Some(board) = &self.board {
            for page in board
                .pages()
                .filter(|p| p.document.kind == gitspace_domain::documents::Kind::Requirement)
                .take(40)
            {
                let id = page.document.key.id.clone();
                let st_label = board
                    .bucket_for_id(&id)
                    .map(|bk| {
                        if bk == gitspace_domain::documents::WorkBucket::Ready
                            && page.document.state.as_deref() == Some("new")
                        {
                            "已立项"
                        } else {
                            bk.label()
                        }
                    })
                    .unwrap_or_else(|| {
                        gitspace_domain::documents::requirement_state_label(
                            page.document.state.as_deref().unwrap_or("new"),
                        )
                    });
                out.push(CommandEntry {
                    group: "需求工作台",
                    label: format!("{id} · {}", page.document.title),
                    subtitle: format!(
                        "{st_label}  ·  {}",
                        if page.document.tags.is_empty() {
                            "无标签".into()
                        } else {
                            page.document.tags.join("、")
                        }
                    ),
                    icon: "list-todo",
                    shortcut: "",
                    keywords: format!(
                        "req requirement 需求 {id} {} {}",
                        page.document.title,
                        page.document.tags.join(" ")
                    ),
                    action: CommandAction::OpenRequirement(id),
                });
            }
        }
    }

    /// 切换全局命令中心直达 CI/CD 指定环境。
    pub(in crate::preview) fn open_cicd_env(
        &mut self,
        env_idx: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ops_cicd(window, cx);
        if let (Some(idx), Some(ops)) = (env_idx, &mut self.ops)
            && idx < ops.cicd.config.environments.len()
        {
            ops.cicd.active_env = idx;
            cx.notify();
        }
    }

    /// 弹出右侧「空间活动中心」原生抽屉（通过壳层事件避免 `Sheet` 裁切）。
    pub(in crate::preview) fn open_activity_sheet(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(WorkspaceEvent::OpenRightDrawer(DrawerKind::Activity));
    }

    /// 构建右侧「空间活动中心」抽屉内容。
    pub(in crate::preview) fn build_activity_drawer_body(
        &self,
        owner: WeakEntity<Self>,
        cx: &App,
    ) -> (String, f32, AnyElement) {
        let snap = self.island_snapshot(cx);
        let latest_run = self.ops.as_ref().and_then(|o| o.cicd.runs.first().cloned());
        let open_shells = self.open_shell_count();
        let bg_items: Vec<(u64, String, String, bool, bool)> = self
            .bg_runs
            .iter()
            .map(|r| {
                (
                    r.id,
                    r.checkout_label.clone(),
                    r.title.clone(),
                    r.is_running(),
                    r.is_shell,
                )
            })
            .collect();
        let last_err = self.error.clone();
        let last_ok = self.receipt.clone();
        let owner = Some(owner);
        let t = cx.theme();
        let mut body = v_flex().w_full().gap_3();

        let o_cicd = owner.clone();
        let o_mcp = owner.clone();
        let o_err = owner.clone();
        let o_ok = owner.clone();

        let mut cicd_card =
            v_flex()
                .w_full()
                .p_3()
                .gap_2()
                .rounded(px(10.))
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.18))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(shell::icon("rocket").size(px(14.)).text_color(
                            if snap.cicd_running {
                                t.primary
                            } else {
                                t.muted_foreground
                            },
                        ))
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("CI/CD 流水线"),
                        )
                        .when_some(o_cicd, |row, o| {
                            row.child(
                                Button::new("drawer-open-cicd")
                                    .xsmall()
                                    .ghost()
                                    .label("打开")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.open_ops_cicd(w, cx));
                                    }),
                            )
                        }),
                );
        if snap.cicd_running {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        ProgressCircle::new("drawer-cicd-prog")
                            .small()
                            .loading(true),
                    )
                    .child(div().text_xs().text_color(t.primary).child(format!(
                        "{} ({}/{})",
                        snap.cicd_stage.as_deref().unwrap_or("执行中"),
                        snap.cicd_done,
                        snap.cicd_total
                    ))),
            );
        } else if let Some(run) = &latest_run {
            cicd_card = cicd_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(shell::badge(
                        if run.passed {
                            "通过"
                        } else if run.cancelled {
                            "中止"
                        } else {
                            "失败"
                        },
                        if run.passed {
                            shell::Tone::Success
                        } else if run.cancelled {
                            shell::Tone::Warning
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.muted_foreground)
                            .child(format!(
                                "{} · {} · {}",
                                run.started_at,
                                run.env_name,
                                run.mode.label()
                            )),
                    ),
            );
        } else {
            cicd_card = cicd_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无执行记录"),
            );
        }
        body = body.child(cicd_card);

        if snap.pending_approvals > 0 {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(shell::pulse_dot("drawer-mcp-dot", t.danger))
                    .child(div().flex_1().text_xs().text_color(t.danger).child(format!(
                        "有 {} 项 MCP 操作等待人工审批",
                        snap.pending_approvals
                    )))
                    .when_some(o_mcp, |row, o| {
                        row.child(
                            Button::new("drawer-open-mcp")
                                .xsmall()
                                .outline()
                                .label("去审批")
                                .on_click(move |_, w, cx| {
                                    let _ = o.update(cx, |v, cx| v.open_mcp_view(w, cx));
                                }),
                        )
                    }),
            );
        }

        let mut bg_card = v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .rounded(px(10.))
            .border_1()
            .border_color(t.border)
            .bg(t.muted.opacity(0.18))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        shell::icon("terminal")
                            .size(px(14.))
                            .text_color(t.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "后台任务 ({}) · 交互终端 ({open_shells})",
                                snap.bg_running
                            )),
                    ),
            );
        if bg_items.is_empty() {
            bg_card = bg_card.child(
                div()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("当前没有后台运行的命令或终端会话。"),
            );
        } else {
            for (id, co_label, title, running, is_shell) in &bg_items {
                let bid = *id;
                let o_focus = owner.clone();
                let o_stop = owner.clone();
                let active_cmd = *running && !*is_shell;
                bg_card = bg_card.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(if active_cmd {
                            shell::pulse_dot(("drawer-bg-dot", bid as usize), t.success)
                        } else if *is_shell && *running {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.primary.opacity(0.65))
                                .into_any_element()
                        } else {
                            div()
                                .size(px(6.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(t.muted_foreground.opacity(0.4))
                                .into_any_element()
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .child(format!("{co_label} · {title}")),
                        )
                        .child(shell::badge(
                            if active_cmd {
                                "运行中"
                            } else if *is_shell && *running {
                                "就绪"
                            } else {
                                "已结束"
                            },
                            if active_cmd {
                                shell::Tone::Success
                            } else {
                                shell::Tone::Neutral
                            },
                            cx,
                        ))
                        .when_some(o_focus, |row, o| {
                            row.child(
                                Button::new(("drawer-bg-open", bid as usize))
                                    .xsmall()
                                    .ghost()
                                    .label("查看")
                                    .on_click(move |_, w, cx| {
                                        let _ = o.update(cx, |v, cx| v.focus_bg_run(bid, w, cx));
                                    }),
                            )
                        })
                        .when(active_cmd, |row| {
                            row.when_some(o_stop, |r, o| {
                                r.child(
                                    Button::new(("drawer-bg-stop", bid as usize))
                                        .xsmall()
                                        .ghost()
                                        .label("停止")
                                        .on_click(move |_, _, cx| {
                                            let _ = o
                                                .update(cx, |v, cx| v.stop_background_run(bid, cx));
                                        }),
                                )
                            })
                        }),
                );
            }
        }
        body = body.child(bg_card);

        if let Some(err) = &last_err {
            let err_detail = err.clone();
            body = body.child(
                v_flex()
                    .w_full()
                    .p_3()
                    .gap_1p5()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.danger.opacity(0.35))
                    .bg(t.danger.opacity(0.06))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.danger)
                            .child("最近错误"),
                    )
                    .child({
                        let mut err_inner = v_flex()
                            .w_full()
                            .min_w_0()
                            .p_2()
                            .gap(px(2.))
                            .font_family(t.mono_font_family.clone())
                            .text_xs()
                            .line_height(px(17.))
                            .text_color(t.foreground);
                        for line in err.split('\n') {
                            err_inner = err_inner.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex_shrink_0()
                                    .whitespace_normal()
                                    .child(if line.is_empty() {
                                        " ".to_owned()
                                    } else {
                                        line.to_owned()
                                    }),
                            );
                        }
                        div()
                            .id("drawer-err-scroll")
                            .w_full()
                            .min_w_0()
                            .max_h(px(300.))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(t.danger.opacity(0.22))
                            .bg(t.muted.opacity(0.32))
                            .child(err_inner)
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .pt_1()
                            .child(
                                Button::new("drawer-err-copy")
                                    .xsmall()
                                    .outline()
                                    .icon(shell::icon("copy").size(px(11.)))
                                    .label("复制详情")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            err_detail.clone(),
                                        ));
                                    }),
                            )
                            .when_some(o_err, |r, o| {
                                r.child(
                                    Button::new("drawer-err-clear")
                                        .xsmall()
                                        .ghost()
                                        .label("清除")
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                v.error = None;
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    ),
            );
        } else if let Some(ok) = &last_ok {
            body = body.child(
                h_flex()
                    .w_full()
                    .p_3()
                    .gap_2()
                    .items_center()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.success.opacity(0.3))
                    .bg(t.success.opacity(0.06))
                    .child(
                        shell::icon("circle-check")
                            .size(px(14.))
                            .text_color(t.success),
                    )
                    .child(div().flex_1().min_w_0().text_xs().child(ok.clone()))
                    .when_some(o_ok, |r, o| {
                        r.child(
                            Button::new("drawer-ok-clear")
                                .xsmall()
                                .ghost()
                                .label("清除")
                                .on_click(move |_, _, cx| {
                                    let _ = o.update(cx, |v, cx| {
                                        v.receipt = None;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            );
        }

        ("空间活动中心".into(), 420.0, body.into_any_element())
    }

    /// 渲染「多仓空间总览」Bento 卡片墙视图（上半区动态洞察与放大排版，下半区仓库矩阵自适应均分对齐，零同步 Git 开销）。
    pub(in crate::preview) fn bento_overview_body(
        &self,
        window: &mut Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = cx.theme();
        let dark = t.is_dark();
        let link_color = t.link;
        let card_bg = shell::card_bg(cx);
        let Some(profile) = &self.session.profile else {
            return shell::panel(cx)
                .flex_1()
                .child(shell::toolbar(cx).child(shell::title("多仓空间总览")))
                .child(shell::empty(
                    "layout-grid",
                    "尚未选择工作区",
                    "请选择客户目录并完成仓库登记后，在此总览全部仓库状态。",
                    cx,
                ))
                .into_any_element();
        };

        let ws_name = short_name(&profile.workspace.root.path);
        let ws_path = profile.workspace.root.path.display().to_string();
        let repo_count = profile.repositories.len();
        let bg_running = self.running_bg_count();
        let approvals = self.pending_approvals_count();
        let recent_runs: Vec<_> = self
            .ops
            .as_ref()
            .map(|o| o.cicd.runs.iter().take(6).cloned().collect())
            .unwrap_or_default();
        let latest_run_tone = recent_runs.first().map(|r| {
            if r.passed {
                ("最近通过", shell::Tone::Success)
            } else if r.cancelled {
                ("最近中止", shell::Tone::Warning)
            } else {
                ("最近失败", shell::Tone::Danger)
            }
        });

        // 先行聚合仓库快照元数据，供主头栏汇总、上半区模板快启与下半区矩阵共用。
        struct RepoCardData {
            idx: usize,
            co: gitspace_domain::CheckoutIdentity,
            name: String,
            rel: String,
            cwd: PathBuf,
            branch_label: String,
            dirty_count: usize,
            repo_checkouts: Vec<(String, PathBuf, String, bool)>,
            repo_tpl_path: Option<PathBuf>,
            wt_count: usize,
            extra_wt_branches: Vec<String>,
            cmd_count: usize,
            cicd_live: Option<gitspace_workspace::TargetRunRecord>,
            latest_commit: Option<(String, String)>,
            cicd_error: Option<String>,
            bg_live: bool,
        }

        let mut repo_items: Vec<RepoCardData> = Vec::with_capacity(repo_count);
        let mut all_templates: Vec<(String, String, PathBuf, gitspace_domain::CheckoutIdentity)> =
            Vec::new();
        let mut total_wts = 0usize;
        let mut total_cmds = 0usize;

        for (idx, co) in profile.repositories.iter().enumerate() {
            let name = self.repo_display_name(&co.relative_path);
            let rel = co.relative_path.display().to_string();
            let cwd = profile.workspace.root.path.join(&co.relative_path);
            let proj_repo = self.runtime.projection().repos.get(&rel);
            let active_git = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .map(|g| {
                    (
                        crate::repositories::head(&g.snapshot.head),
                        g.status.changes.len(),
                    )
                })
                .or_else(|| proj_repo.map(|p| (p.branch.clone(), p.dirty_count)));
            let cicd_live = self.ops.as_ref().and_then(|o| {
                o.cicd
                    .live_targets
                    .iter()
                    .find(|r| r.repo_rel == rel)
                    .cloned()
            });
            let primary_choice_branch = self.ops.as_ref().and_then(|o| {
                o.cicd
                    .choices
                    .get(&rel)
                    .and_then(|c| c.checkouts.iter().find(|x| x.is_primary))
                    .map(|x| x.branch.as_str())
            });
            let branch_label = resolve_overview_branch_label(
                active_git.as_ref().map(|(br, _)| br.as_str()),
                primary_choice_branch,
                cicd_live.as_ref().map(|c| c.branch.as_str()),
            );
            let dirty_count = active_git.map(|(_, n)| n).unwrap_or(0);
            let mut repo_checkouts: Vec<(String, PathBuf, String, bool)> = self
                .ops
                .as_ref()
                .and_then(|o| o.cicd.choices.get(&rel))
                .map(|c| {
                    c.checkouts
                        .iter()
                        .map(|x| {
                            (
                                x.label.clone(),
                                x.path.clone(),
                                x.branch.clone(),
                                x.is_primary,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    self.ops
                        .as_ref()
                        .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == rel))
                        .map(|r| {
                            r.checkouts
                                .iter()
                                .enumerate()
                                .map(|(ci, (lbl, path))| {
                                    let br =
                                        lbl.split(" · ").nth(1).unwrap_or(lbl.as_str()).to_owned();
                                    (lbl.clone(), path.clone(), br, ci == 0)
                                })
                                .collect::<Vec<_>>()
                        })
                })
                .unwrap_or_default();
            if let Some(board) = &self.board {
                for tpl in board.template_worktrees() {
                    if tpl.repo == rel && !repo_checkouts.iter().any(|(_, p, _, _)| p == &tpl.path)
                    {
                        repo_checkouts.push((
                            format!("模板工作树 · {}", tpl.branch),
                            tpl.path.clone(),
                            tpl.branch.clone(),
                            false,
                        ));
                    }
                }
            }
            for (_, path, branch, _) in &repo_checkouts {
                if super::git::commands::is_template_worktree_path(path)
                    && !all_templates.iter().any(|(_, _, p, _)| p == path)
                {
                    all_templates.push((name.clone(), branch.clone(), path.clone(), co.clone()));
                }
            }
            let repo_tpl_path = repo_checkouts
                .iter()
                .find(|(_, path, _, _)| super::git::commands::is_template_worktree_path(path))
                .map(|(_, path, _, _)| path.clone());
            let wt_count = repo_checkouts.len().max(1);
            total_wts += wt_count;
            let extra_wt_branches: Vec<String> = repo_checkouts
                .iter()
                .filter(|(_, _, _, is_primary)| !*is_primary)
                .map(|(_, _, branch, _)| branch.clone())
                .collect();
            let cmd_count = self
                .ops
                .as_ref()
                .and_then(|o| o.repo_ops.repos.iter().find(|r| r.rel == rel))
                .map(|r| r.commands.len())
                .unwrap_or(0);
            total_cmds += cmd_count;
            let latest_commit: Option<(String, String)> = self
                .git
                .as_ref()
                .filter(|g| g.snapshot.checkout == *co)
                .and_then(|g| {
                    g.snapshot.commits.first().map(|c| {
                        let oid = c.oid.short().to_owned();
                        (oid, c.subject.clone())
                    })
                })
                .or_else(|| {
                    cicd_live
                        .as_ref()
                        .filter(|c| !c.commit_oid.is_empty())
                        .map(|c| {
                            let short = if c.commit_oid.len() >= 8 {
                                c.commit_oid[..8].to_owned()
                            } else {
                                c.commit_oid.clone()
                            };
                            (short, c.branch.clone())
                        })
                });
            let cicd_error = cicd_live
                .as_ref()
                .filter(|c| c.stage == gitspace_workspace::TargetStage::Failed)
                .and_then(|c| c.error.clone());
            let bg_live = self.running_bg_for_checkout(co).is_some();

            repo_items.push(RepoCardData {
                idx,
                co: co.clone(),
                name,
                rel,
                cwd,
                branch_label,
                dirty_count,
                repo_checkouts,
                repo_tpl_path,
                wt_count,
                extra_wt_branches,
                cmd_count,
                cicd_live,
                latest_commit,
                cicd_error,
                bg_live,
            });
        }

        let has_hdr_status = bg_running > 0 || approvals > 0 || latest_run_tone.is_some();
        let active_preset = crate::themes::active_preset(cx);
        let active_style = crate::themes::active_style(cx);
        let show_ornaments = crate::themes::ornaments_enabled(cx);
        let show_corner_marks = show_ornaments
            && matches!(
                active_style.surface,
                crate::themes::ThemeSurfaceStyle::Engraved
                    | crate::themes::ThemeSurfaceStyle::Lacquer
            );
        let header_seal = if show_ornaments && !active_preset.seal.is_empty() {
            Some(shell::seal_stamp(
                &active_preset.seal,
                link_color,
                dark,
                false,
                cx,
            ))
        } else {
            None
        };
        let header_quote = if show_ornaments && !active_preset.quote.is_empty() {
            Some(active_preset.quote.clone())
        } else {
            None
        };
        let header = h_flex()
            .relative()
            .w_full()
            .h(px(56.))
            .flex_shrink_0()
            .px_5()
            .gap_3()
            .items_center()
            .rounded_t(px(11.))
            .border_b_1()
            .border_color(t.border.opacity(0.5))
            .bg(linear_gradient(
                90.,
                linear_color_stop(
                    shell::mix_hsla(card_bg, link_color, if dark { 0.08 } else { 0.035 }),
                    0.0,
                ),
                linear_color_stop(card_bg, 1.0),
            ))
            .when(show_corner_marks, |el| {
                el.child(shell::corner_ornaments(link_color))
            })
            .child(icon_badge(
                "layout-grid",
                link_color,
                32.0,
                16.0,
                10.0,
                dark,
                card_bg,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(crate::themes::type_scale(cx).heading)
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(t.foreground)
                                    .child(ws_name),
                            )
                            .when_some(header_seal, |r, stamp| r.child(stamp)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(crate::themes::type_scale(cx).compact)
                                    .text_color(t.muted_foreground)
                                    .child(format!(
                                        "空间总览 · {repo_count} 仓 · {total_wts} 工作树 · {total_cmds} 命令"
                                    )),
                            )
                            .when_some(header_quote, |r, quote| {
                                r.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(crate::themes::type_scale(cx).caption)
                                        .text_color(t.muted_foreground.opacity(0.76))
                                        .child(format!("· 「{quote}」")),
                                )
                            }),
                    ),
            )
            .when(bg_running > 0, |bar| {
                bar.child(shell::status_pill(
                    format!("运行中 {bg_running}"),
                    shell::Tone::Success,
                    true,
                    cx,
                ))
            })
            .when(approvals > 0, |bar| {
                bar.child(shell::status_pill(
                    format!("待审批 {approvals}"),
                    shell::Tone::Danger,
                    true,
                    cx,
                ))
            })
            .when_some(latest_run_tone, |bar, (lbl, tone)| {
                bar.child(
                    div()
                        .id("bento-hdr-run-pill")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .child(shell::status_pill(lbl, tone, true, cx)),
                )
            })
            .when(has_hdr_status, |bar| {
                bar.child(
                    div()
                        .w(px(1.))
                        .h(px(16.))
                        .flex_shrink_0()
                        .bg(t.border.opacity(0.55)),
                )
            })
            .child(
                Button::new("bento-goto-cicd")
                    .small()
                    .outline()
                    .icon(shell::icon("rocket").size(px(12.)))
                    .label("CI/CD 流水线")
                    .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
            )
            .child(
                Button::new("bento-refresh")
                    .small()
                    .ghost()
                    .icon(shell::icon("refresh-cw").size(px(13.)))
                    .tooltip("重新扫描工作区仓库   ⌘R")
                    .on_click(cx.listener(|v, _, w, cx| v.refresh(w, cx))),
            );

        // 上半区卡片 1：文档与需求动态（严格取最新 `shelf_seq` 数据源与统一领域统计口径）。
        let board_is_fresher = self.board.is_some()
            && (self.desk.is_none() || self.board_shelf_seq >= self.desk_shelf_seq);
        let board_counts = self
            .board
            .as_ref()
            .map(super::work::Board::requirement_counts);
        let desk_unified_counts = self.desk.as_ref().map(|d| {
            let empty_drafts = std::collections::BTreeMap::new();
            let empty_wts = std::collections::BTreeMap::new();
            let empty_wt_only = std::collections::BTreeSet::new();
            gitspace_application::work::count_requirements(
                &d.opened.shelf.library.pages,
                &empty_drafts,
                &empty_wts,
                &empty_wt_only,
            )
        });
        let work_count = if board_is_fresher {
            board_counts.map(|c| c.total_requirements)
        } else {
            desk_unified_counts
                .map(|c| c.total_requirements)
                .or_else(|| board_counts.map(|c| c.total_requirements))
        }
        .unwrap_or_else(|| self.runtime.projection().docs.req_count);
        let board_recent = || {
            self.board.as_ref().map(|b| {
                let mut list: Vec<_> = b
                    .pages()
                    .filter(|pg| pg.document.kind == gitspace_domain::documents::Kind::Requirement)
                    .map(|pg| {
                        let st = pg.document.state.clone().unwrap_or_else(|| "new".into());
                        (
                            pg.document.key.id.clone(),
                            pg.document.title.clone(),
                            st,
                            pg.document.tags.clone(),
                            true,
                        )
                    })
                    .collect();
                list.sort_by(|a, b| b.0.cmp(&a.0));
                list.truncate(8);
                list
            })
        };
        let recent_docs: Vec<(String, String, String, Vec<String>, bool)> = if board_is_fresher {
            board_recent()
                .filter(|v| !v.is_empty())
                .or_else(|| self.desk.as_ref().map(super::documents::Desk::recent_pages))
        } else {
            self.desk
                .as_ref()
                .map(super::documents::Desk::recent_pages)
                .filter(|v| !v.is_empty())
                .or_else(board_recent)
        }
        .unwrap_or_default();
        let active_req_count = if board_is_fresher {
            board_counts.map(|c| c.active())
        } else {
            desk_unified_counts
                .map(|c| c.active())
                .or_else(|| board_counts.map(|c| c.active()))
        }
        .unwrap_or(0);

        let mut docs_body = v_flex().w_full().flex_1().p_2().gap_0();
        if recent_docs.is_empty() {
            docs_body = docs_body.child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_5()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(crate::themes::type_scale(cx).body)
                            .text_color(t.muted_foreground)
                            .child("尚未加载本区文档与需求动态。"),
                    )
                    .child(
                        Button::new("bento-load-docs")
                            .small()
                            .outline()
                            .label("载入文档")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.read_work(false, w, cx);
                                v.open_documents(w, cx);
                            })),
                    ),
            );
        } else {
            for (didx, (did, title, state, tags, is_requirement)) in recent_docs.iter().enumerate()
            {
                let doc_id = did.clone();
                let is_req = *is_requirement;
                let tip_text = format!("{did} · {title}");
                let (state_label, state_tone) = doc_state_meta(state.as_str());
                let state_color = match state_tone {
                    shell::Tone::Success => t.success,
                    shell::Tone::Warning => t.warning,
                    shell::Tone::Danger => t.danger,
                    shell::Tone::Primary => link_color,
                    shell::Tone::Neutral => t.muted_foreground,
                };
                docs_body = docs_body.child(
                    h_flex()
                        .id(("bento-doc", didx))
                        .w_full()
                        .min_h(px(38.))
                        .px_3()
                        .py(px(7.))
                        .gap_2p5()
                        .items_center()
                        .rounded(px(8.))
                        .when(didx > 0, |el| {
                            el.border_t_1().border_color(t.border.opacity(0.28))
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .tooltip(move |w, cx| Tooltip::new(tip_text.clone()).build(w, cx))
                        .on_click(cx.listener(move |v, _, w, cx| {
                            if is_req {
                                v.jump_to_work(
                                    WorkJump {
                                        req_id: Some(doc_id.clone()),
                                        repo: None,
                                        kind: WorkJumpKind::View,
                                    },
                                    w,
                                    cx,
                                );
                            } else {
                                v.pending_doc_id = Some(doc_id.clone());
                                v.navigate_view(PrimaryView::Documents.index(), w, cx);
                            }
                        }))
                        .child(
                            h_flex()
                                .w(px(58.))
                                .flex_shrink_0()
                                .gap(px(6.))
                                .items_center()
                                .child(
                                    div()
                                        .size(px(7.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(state_color),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(state_color)
                                        .child(state_label.to_owned()),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(crate::themes::type_scale(cx).title)
                                .line_height(px(21.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(title.clone()),
                        )
                        .children(tags.iter().take(2).map(|tag| {
                            div()
                                .flex_shrink_0()
                                .h(px(21.))
                                .max_w(px(76.))
                                .px_2()
                                .flex()
                                .items_center()
                                .truncate()
                                .rounded(px(6.))
                                .bg(link_color.opacity(if dark { 0.16 } else { 0.085 }))
                                .text_size(crate::themes::type_scale(cx).compact)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(link_color)
                                .child(tag.clone())
                        })),
                );
            }
        }
        let docs_summary = overview_card(cx)
            .flex_grow(1.4)
            .flex_basis(px(370.))
            .min_w(px(300.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "book-open",
                        link_color,
                        28.0,
                        14.0,
                        8.0,
                        dark,
                        card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(crate::themes::type_scale(cx).title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("文档与需求动态"),
                    )
                    .when(active_req_count > 0, |r| {
                        r.child(shell::status_pill(
                            format!("进行中 {active_req_count}"),
                            shell::Tone::Primary,
                            true,
                            cx,
                        ))
                    })
                    .when(self.runtime.projection().work.triage_count > 0, |r| {
                        r.child(shell::status_pill(
                            format!("待分诊 {}", self.runtime.projection().work.triage_count),
                            shell::Tone::Warning,
                            true,
                            cx,
                        ))
                    })
                    .when(self.runtime.projection().work.idle_worktrees > 0, |r| {
                        r.child(shell::status_pill(
                            format!("闲置树 {}", self.runtime.projection().work.idle_worktrees),
                            shell::Tone::Neutral,
                            true,
                            cx,
                        ))
                    })
                    .child(
                        Button::new("bento-new-work")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("plus").size(px(12.)))
                            .label("新建")
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Work.index(), w, cx);
                                v.read_work(true, w, cx);
                            })),
                    )
                    .child(
                        Button::new("bento-goto-docs")
                            .xsmall()
                            .ghost()
                            .label("文档库")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Documents.index(), w, cx)
                            })),
                    ),
            )
            .child(docs_body);

        // 上半区卡片 2：近期 CI/CD 流水线（部署时间线 + 非零统计与迷你比例条）。
        let mut cicd_body = v_flex().w_full().flex_1().p_2().gap_0();
        if recent_runs.is_empty() {
            cicd_body = cicd_body.child(
                div()
                    .px_3()
                    .py_5()
                    .text_size(crate::themes::type_scale(cx).body)
                    .text_color(t.muted_foreground)
                    .child("尚未运行过本地 CI/CD 流水线，点击右上角即可打开。"),
            );
        } else {
            for (ridx, rec) in recent_runs.iter().enumerate() {
                let ok_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Passed)
                    .count();
                let fail_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Failed)
                    .count();
                let abort_n = rec
                    .targets
                    .iter()
                    .filter(|x| x.stage == gitspace_workspace::TargetStage::Cancelled)
                    .count();
                let (st_lbl, st_color) = if rec.passed {
                    ("通过", t.success)
                } else if rec.cancelled {
                    ("中止", t.warning)
                } else {
                    ("失败", t.danger)
                };
                let has_counts = ok_n > 0 || fail_n > 0 || abort_n > 0;
                cicd_body = cicd_body.child(
                    h_flex()
                        .id(("bento-run", ridx))
                        .w_full()
                        .px_3()
                        .py_2p5()
                        .gap_3()
                        .items_center()
                        .rounded(px(8.))
                        .when(ridx > 0, |el| {
                            el.border_t_1().border_color(t.border.opacity(0.28))
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx)))
                        .child(
                            div()
                                .w(px(3.))
                                .h(px(28.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(st_color),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(crate::themes::type_scale(cx).title)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.foreground)
                                        .child(format!("{} · {}", rec.env_name, rec.mode.label())),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(st_color)
                                                .child(st_lbl),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(t.muted_foreground.opacity(0.55))
                                                .child("·"),
                                        )
                                        .child(
                                            shell::icon("clock")
                                                .size(px(11.))
                                                .flex_shrink_0()
                                                .text_color(t.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family(t.mono_font_family.clone())
                                                .text_color(t.muted_foreground)
                                                .child(rec.started_at.clone()),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .items_end()
                                .gap(px(5.))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .font_family(t.mono_font_family.clone())
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(!has_counts, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.muted_foreground)
                                                    .child("0 目标"),
                                            )
                                        })
                                        .when(ok_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.success)
                                                    .child(format!("通过 {ok_n}")),
                                            )
                                        })
                                        .when(fail_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.danger)
                                                    .child(format!("失败 {fail_n}")),
                                            )
                                        })
                                        .when(abort_n > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(t.warning)
                                                    .child(format!("中止 {abort_n}")),
                                            )
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .w(px(52.))
                                        .h(px(4.))
                                        .rounded_full()
                                        .overflow_hidden()
                                        .bg(t.muted)
                                        .when(ok_n > 0, |bar| {
                                            bar.child(
                                                div().h_full().flex_grow(ok_n as f32).bg(t.success),
                                            )
                                        })
                                        .when(fail_n > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .flex_grow(fail_n as f32)
                                                    .bg(t.danger),
                                            )
                                        })
                                        .when(abort_n > 0, |bar| {
                                            bar.child(
                                                div()
                                                    .h_full()
                                                    .flex_grow(abort_n as f32)
                                                    .bg(t.warning),
                                            )
                                        }),
                                ),
                        ),
                );
            }
        }
        let cicd_summary = overview_card(cx)
            .flex_grow(1.15)
            .flex_basis(px(320.))
            .min_w(px(280.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "rocket", link_color, 28.0, 14.0, 8.0, dark, card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(crate::themes::type_scale(cx).title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("近期 CI/CD 流水线"),
                    )
                    .when(!recent_runs.is_empty(), |r| {
                        r.child(shell::count_badge(recent_runs.len(), cx))
                    })
                    .child(
                        Button::new("bento-cicd-all")
                            .xsmall()
                            .ghost()
                            .label("前往")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| v.open_ops_cicd(w, cx))),
                    ),
            )
            .child(cicd_body);

        // 上半区卡片 3：工作区实时动态（一体式指标带 + 极简模板环境行 + 可复制路径脚条）。
        let kpi_cell = |id: &'static str,
                        label: &'static str,
                        value: usize,
                        accent: Hsla,
                        highlight: bool,
                        pulse: bool|
         -> Stateful<Div> {
            v_flex()
                .id(id)
                .flex_1()
                .min_w_0()
                .px_3()
                .py_2p5()
                .gap(px(2.))
                .cursor_pointer()
                .hover(|s| s.bg(t.list_hover.opacity(0.75)))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .when(pulse, |r| r.child(shell::pulse_dot((id, 1usize), accent)))
                        .child(
                            div()
                                .text_size(crate::themes::type_scale(cx).display)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if highlight { accent } else { t.foreground })
                                .child(value.to_string()),
                        ),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(crate::themes::type_scale(cx).compact)
                        .text_color(t.muted_foreground)
                        .child(label),
                )
        };

        let mut activity_mid = v_flex().w_full().px_3().py_2p5().gap_2();
        if !all_templates.is_empty() {
            let mut tpl_box = v_flex().w_full().gap_1().child(
                h_flex()
                    .px_1()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_size(crate::themes::type_scale(cx).compact)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.muted_foreground)
                            .child("本地模板开发环境"),
                    )
                    .child(shell::count_badge(all_templates.len(), cx)),
            );
            for (tidx, (rname, br, path, co)) in all_templates.into_iter().take(6).enumerate() {
                let rel_ops = co.relative_path.display().to_string();
                let path_ops = path.clone();
                let path_term = path.clone();
                let path_git = path;
                let co_term = co.clone();
                let co_git = co;
                tpl_box = tpl_box.child(
                    h_flex()
                        .w_full()
                        .min_h(px(32.))
                        .px_2()
                        .py(px(3.))
                        .gap_2()
                        .items_center()
                        .rounded(px(7.))
                        .hover(|s| s.bg(t.list_hover))
                        .child(
                            shell::icon("cpu")
                                .size(px(13.))
                                .flex_shrink_0()
                                .text_color(link_color.opacity(0.85)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .truncate()
                                .text_size(crate::themes::type_scale(cx).body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child(rname),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(72.))
                                .truncate()
                                .font_family(t.mono_font_family.clone())
                                .text_size(crate::themes::type_scale(cx).compact)
                                .text_color(t.muted_foreground)
                                .child(br),
                        )
                        .child(
                            Button::new(("bento-tpl-ops", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("play").size(px(11.)))
                                .label("启动")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_ops_for_checkout(
                                        rel_ops.clone(),
                                        path_ops.clone(),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new(("bento-tpl-term", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("terminal").size(px(11.)))
                                .tooltip("在内置终端打开该模板工作树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    let id = v.start_terminal_session(
                                        co_term.clone(),
                                        path_term.clone(),
                                        w,
                                        cx,
                                    );
                                    v.focus_bg_run(id, w, cx);
                                })),
                        )
                        .child(
                            Button::new(("bento-tpl-git", tidx))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("git-branch").size(px(11.)))
                                .tooltip("在 Git 视图打开该模板工作树")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_repo_worktree(co_git.clone(), path_git.clone(), w, cx);
                                })),
                        ),
                );
            }
            activity_mid = activity_mid.child(tpl_box);
        }
        let live_runs: Vec<(u64, String, String)> = self
            .bg_runs
            .iter()
            .filter(|r| r.is_running())
            .take(4)
            .map(|r| (r.id, r.checkout_label.clone(), r.title.clone()))
            .collect();
        if !live_runs.is_empty() {
            let mut bg_box = v_flex()
                .w_full()
                .gap_1()
                .pt_2()
                .border_t_1()
                .border_color(t.border.opacity(0.45))
                .child(
                    div()
                        .text_size(crate::themes::type_scale(cx).compact)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.muted_foreground)
                        .child("运行中的后台会话"),
                );
            for (bidx, (rid, label, title)) in live_runs.into_iter().enumerate() {
                bg_box = bg_box.child(
                    h_flex()
                        .id(("bento-bg-live", bidx))
                        .w_full()
                        .px_2()
                        .py(px(4.))
                        .gap_2()
                        .items_center()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|s| s.bg(t.list_hover))
                        .on_click(cx.listener(move |v, _, w, cx| v.focus_bg_run(rid, w, cx)))
                        .child(shell::pulse_dot(("bento-live-dot", bidx), t.success))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(crate::themes::type_scale(cx).body)
                                .text_color(t.foreground)
                                .child(format!("{label} · {title}")),
                        ),
                );
            }
            activity_mid = activity_mid.child(bg_box);
        }

        let ws_path_tip = ws_path.clone();
        let activity_summary = overview_card(cx)
            .flex_grow(1.0)
            .flex_basis(px(290.))
            .min_w(px(260.))
            .min_h(px(280.))
            .child(
                h_flex()
                    .w_full()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border.opacity(0.45))
                    .child(icon_badge(
                        "activity",
                        if bg_running > 0 {
                            t.success
                        } else {
                            link_color
                        },
                        28.0,
                        14.0,
                        8.0,
                        dark,
                        card_bg,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(crate::themes::type_scale(cx).title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("工作区实时动态"),
                    )
                    .child(
                        Button::new("bento-open-sheet")
                            .xsmall()
                            .ghost()
                            .label("活动中心")
                            .child(shell::icon("arrow-up-right").size(px(12.)))
                            .on_click(cx.listener(|v, _, w, cx| v.open_activity_sheet(w, cx))),
                    ),
            )
            .child(
                div().w_full().px_3().pt_3().child(
                    h_flex()
                        .w_full()
                        .overflow_hidden()
                        .rounded(px(11.))
                        .border_1()
                        .border_color(t.border.opacity(0.45))
                        .bg(shell::mix_hsla(card_bg, t.muted, 0.5))
                        .child(
                            kpi_cell(
                                "bento-kpi-work",
                                "需求总数",
                                work_count,
                                link_color,
                                false,
                                false,
                            )
                            .rounded_l(px(10.))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Work.index(), w, cx)
                            })),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(34.))
                                .flex_shrink_0()
                                .bg(t.border.opacity(0.45)),
                        )
                        .child(
                            kpi_cell(
                                "bento-kpi-bg",
                                "后台会话",
                                self.bg_runs.len(),
                                t.success,
                                bg_running > 0,
                                bg_running > 0,
                            )
                            .on_click(cx.listener(|v, _, w, cx| v.open_activity_sheet(w, cx))),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(34.))
                                .flex_shrink_0()
                                .bg(t.border.opacity(0.45)),
                        )
                        .child(
                            kpi_cell(
                                "bento-kpi-mcp",
                                "MCP 待审批",
                                approvals,
                                t.danger,
                                approvals > 0,
                                approvals > 0,
                            )
                            .rounded_r(px(10.))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.navigate_view(PrimaryView::Mcp.index(), w, cx)
                            })),
                        ),
                ),
            )
            .child(activity_mid)
            .child(div().flex_1())
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .rounded_b(px(13.))
                    .border_t_1()
                    .border_color(t.border.opacity(0.45))
                    .bg(shell::mix_hsla(card_bg, t.muted, 0.3))
                    .child(
                        shell::icon("folder")
                            .size(px(12.5))
                            .flex_shrink_0()
                            .text_color(t.muted_foreground),
                    )
                    .child(
                        div()
                            .id("bento-ws-path")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(t.mono_font_family.clone())
                            .text_size(crate::themes::type_scale(cx).compact)
                            .text_color(t.muted_foreground)
                            .tooltip(move |w, cx| Tooltip::new(ws_path_tip.clone()).build(w, cx))
                            .child(ws_path.clone()),
                    )
                    .child(
                        shell::CopyButton::new("bento-copy-ws-path")
                            .value(ws_path)
                            .tooltip("复制工作区根目录路径"),
                    ),
            );

        // 下半区：已登记仓库 Bento 卡片矩阵（按可用宽度智能均分行，例如 5 仓呈 3 + 2 齐平排布）。
        let avail_w = (f32::from(window.viewport_size().width) - 60.0 - 56.0).max(320.0);
        let max_cols = if avail_w >= 1220.0 {
            4
        } else if avail_w >= 880.0 {
            3
        } else if avail_w >= 580.0 {
            2
        } else {
            1
        };
        let row_counts = bento_row_counts(repo_items.len(), max_cols);
        let mut repo_iter = repo_items.into_iter();
        let mut repo_rows_el = v_flex().w_full().gap_3p5();

        for row_cols in row_counts {
            let mut row_el = h_flex().w_full().gap_3p5().items_stretch();
            for _ in 0..row_cols {
                let Some(item) = repo_iter.next() else { break };
                let idx = item.idx;
                let co = item.co;
                let rel = item.rel;
                let is_failed = item
                    .cicd_live
                    .as_ref()
                    .is_some_and(|c| c.stage == gitspace_workspace::TargetStage::Failed);
                let has_semantic_state = is_failed || item.bg_live || item.dirty_count > 0;
                let state_accent = if is_failed {
                    t.danger
                } else if item.bg_live {
                    t.success
                } else if item.dirty_count > 0 {
                    t.warning
                } else {
                    link_color
                };
                let hover_shadow = shell::card_hover_shadow(state_accent, cx);
                let repo_key = shell::stable_key(&rel);
                let max_wt_chips = if row_cols <= 2 { 3 } else { 2 };
                let chip_max_w = if row_cols <= 2 { px(210.) } else { px(156.) };
                let telemetry_text = match (item.wt_count > 1, item.cmd_count > 0) {
                    (true, true) => Some(format!("{} 树 · {} 命令", item.wt_count, item.cmd_count)),
                    (true, false) => Some(format!("{} 树", item.wt_count)),
                    (false, true) => Some(format!("{} 命令", item.cmd_count)),
                    (false, false) => None,
                };

                let co_open = co.clone();
                let co_git = co.clone();
                let co_term = co.clone();
                let rel_ops = rel.clone();
                let cwd_ops = item.cwd.clone();
                let cwd_term = item.cwd;
                let rel_tip = rel.clone();

                let repo_icon_el = if has_semantic_state {
                    icon_badge("folder-git-2", state_accent, 32.0, 15.5, 9.0, dark, card_bg)
                } else {
                    div()
                        .size(px(32.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(t.border.opacity(0.5))
                        .bg(shell::mix_hsla(card_bg, t.muted, 0.65))
                        .child(
                            shell::icon("folder-git-2")
                                .size(px(15.5))
                                .text_color(link_color),
                        )
                };

                let card_inner = overview_card(cx)
                    .id(("bento-card", repo_key))
                    .w_full()
                    .h_full()
                    .cursor_pointer()
                    .hover(move |s| {
                        s.border_color(state_accent.opacity(0.48))
                            .shadow(hover_shadow.clone())
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let q = v.query_for_checkout(co_open.clone());
                        v.open_git(q, w, cx);
                    }))
                    .when(has_semantic_state, |card| {
                        card.child(
                            div()
                                .mx(px(14.))
                                .h(px(2.5))
                                .flex_shrink_0()
                                .rounded_b_full()
                                .bg(linear_gradient(
                                    90.,
                                    linear_color_stop(state_accent.opacity(0.72), 0.0),
                                    linear_color_stop(state_accent.opacity(0.14), 1.0),
                                )),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .w_full()
                            .p_3p5()
                            .gap_2p5()
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2p5()
                                    .items_center()
                                    .child(repo_icon_el)
                                    .child(
                                        div()
                                            .id(("bento-name", repo_key))
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(crate::themes::type_scale(cx).title)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(t.foreground)
                                            .tooltip(move |w, cx| {
                                                Tooltip::new(rel_tip.clone()).build(w, cx)
                                            })
                                            .child(item.name),
                                    )
                                    .when_some(telemetry_text, |row, txt| {
                                        row.child(
                                            div()
                                                .flex_shrink_0()
                                                .font_family(t.mono_font_family.clone())
                                                .font_features(shell::tabular_figures())
                                                .text_size(crate::themes::type_scale(cx).compact)
                                                .text_color(t.muted_foreground)
                                                .child(txt),
                                        )
                                    })
                                    .when(item.bg_live, |row| {
                                        row.child(shell::pulse_dot(
                                            ("bento-bg-dot", repo_key),
                                            t.success,
                                        ))
                                    })
                                    .when(item.dirty_count > 0, |row| {
                                        row.child(shell::status_pill(
                                            format!("{} 变更", item.dirty_count),
                                            shell::Tone::Warning,
                                            true,
                                            cx,
                                        ))
                                    })
                                    .when_some(item.cicd_live.as_ref(), |row, rec| {
                                        row.child(shell::status_pill(
                                            rec.stage.label(),
                                            super::ops::cicd::stage_tone(rec.stage),
                                            true,
                                            cx,
                                        ))
                                    }),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .flex_wrap()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .h(px(24.))
                                            .max_w(relative(0.82))
                                            .px_2()
                                            .gap_1p5()
                                            .items_center()
                                            .rounded(px(6.))
                                            .bg(shell::mix_hsla(card_bg, t.muted, 0.72))
                                            .text_size(crate::themes::type_scale(cx).compact)
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(t.foreground)
                                            .child(
                                                shell::icon("git-branch")
                                                    .size(px(12.))
                                                    .flex_shrink_0()
                                                    .text_color(if has_semantic_state {
                                                        state_accent
                                                    } else {
                                                        link_color
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .font_family(t.mono_font_family.clone())
                                                    .child(item.branch_label),
                                            ),
                                    )
                                    .when_some(
                                        item.cicd_live.as_ref().and_then(|c| c.artifact_bytes),
                                        |r, sz| {
                                            r.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .font_family(t.mono_font_family.clone())
                                                    .text_size(crate::themes::type_scale(cx).compact)
                                                    .text_color(t.muted_foreground)
                                                    .child(format_bytes(sz)),
                                            )
                                        },
                                    ),
                            )
                            .when(!item.extra_wt_branches.is_empty(), |card| {
                                let overflow =
                                    item.extra_wt_branches.len().saturating_sub(max_wt_chips);
                                card.child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .flex_wrap()
                                        .items_center()
                                        .children(
                                            item.extra_wt_branches
                                                .into_iter()
                                                .take(max_wt_chips)
                                                .map(|br| {
                                                    div()
                                                        .max_w(chip_max_w)
                                                        .truncate()
                                                        .px_2()
                                                        .py(px(2.))
                                                        .rounded(px(5.))
                                                        .bg(t.muted.opacity(0.48))
                                                        .text_size(crate::themes::type_scale(cx).caption)
                                                        .font_family(t.mono_font_family.clone())
                                                        .text_color(t.muted_foreground)
                                                        .child(br)
                                                }),
                                        )
                                        .when(overflow > 0, |r| {
                                            r.child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(2.))
                                                    .rounded(px(5.))
                                                    .bg(t.muted.opacity(0.45))
                                                    .text_size(crate::themes::type_scale(cx).caption)
                                                    .text_color(t.muted_foreground)
                                                    .child(format!("+{overflow}")),
                                            )
                                        }),
                                )
                            })
                            .when_some(item.latest_commit, |card, (sha, subj)| {
                                card.child(
                                    h_flex()
                                        .w_full()
                                        .gap_1p5()
                                        .items_center()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(link_color.opacity(if dark {
                                                    0.18
                                                } else {
                                                    0.10
                                                }))
                                                .font_family(t.mono_font_family.clone())
                                                .text_size(crate::themes::type_scale(cx).caption)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(link_color)
                                                .child(sha),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(crate::themes::type_scale(cx).compact)
                                                .text_color(t.muted_foreground)
                                                .child(subj),
                                        ),
                                )
                            })
                            .when_some(item.cicd_error, |card, err| {
                                card.child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(t.danger.opacity(0.28))
                                        .bg(t.danger.opacity(0.08))
                                        .text_size(crate::themes::type_scale(cx).compact)
                                        .text_color(t.danger)
                                        .child(err),
                                )
                            })
                            .child(div().flex_1()),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .px_3p5()
                            .py_2()
                            .gap_1()
                            .items_center()
                            .rounded_b(px(13.))
                            .border_t_1()
                            .border_color(t.border.opacity(0.42))
                            .bg(shell::mix_hsla(card_bg, t.muted, 0.30))
                                    .child(
                                        Button::new(("bento-git", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("git-branch").size(px(11.)))
                                            .label("Git")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                let q = v.query_for_checkout(co_git.clone());
                                                v.open_git(q, w, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("bento-ops", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("play").size(px(11.)))
                                            .label("命令")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                v.open_ops_for_checkout(
                                                    rel_ops.clone(),
                                                    cwd_ops.clone(),
                                                    w,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new(("bento-term", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("terminal").size(px(11.)))
                                            .label("终端")
                                            .on_click(cx.listener(move |v, _, w, cx| {
                                                cx.stop_propagation();
                                                let id = v.start_terminal_session(
                                                    co_term.clone(),
                                                    cwd_term.clone(),
                                                    w,
                                                    cx,
                                                );
                                                v.focus_bg_run(id, w, cx);
                                            })),
                                    )
                                    .child(div().flex_1())
                                    .when(item.repo_checkouts.len() > 1, |bar| {
                                        let wt_list = item.repo_checkouts.clone();
                                        let co_primary = co.clone();
                                        let rel_menu = rel.clone();
                                        let owner_menu = cx.weak_entity();
                                        bar.child(
                                            div()
                                                .id(("bento-wt-wrap", idx))
                                                .flex_shrink_0()
                                                .on_click(|_, _, cx| cx.stop_propagation())
                                                .child(
                                                    Button::new(("bento-wt-menu", idx))
                                                        .xsmall()
                                                        .ghost()
                                                        .icon(
                                                            shell::icon("folder-open")
                                                                .size(px(11.)),
                                                        )
                                                        .label(format!("工作树 {}", wt_list.len()))
                                                        .child(
                                                            shell::icon("chevron-down")
                                                                .size(px(10.)),
                                                        )
                                                        .tooltip(
                                                            "快速打开主检出、模板工作树或需求工作树",
                                                        )
                                                        .dropdown_menu(move |mut menu, _, _| {
                                                            let primary_co: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, _, _, p)| *p)
                                                                .collect();
                                                            let templates: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, _, p)| {
                                                                    !*p && super::git::commands::is_template_worktree_path(path)
                                                                })
                                                                .collect();
                                                            let reqs: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, br, p)| {
                                                                    !*p && !super::git::commands::is_template_worktree_path(path)
                                                                        && super::work::extract_req_from_worktree(br, path).is_some()
                                                                })
                                                                .collect();
                                                            let others: Vec<_> = wt_list
                                                                .iter()
                                                                .filter(|(_, path, br, p)| {
                                                                    !*p && !super::git::commands::is_template_worktree_path(path)
                                                                        && super::work::extract_req_from_worktree(br, path).is_none()
                                                                })
                                                                .collect();
                                                            if !primary_co.is_empty() {
                                                                menu = menu.label("主检出");
                                                                for (lbl, path, _, _) in primary_co
                                                                {
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            lbl.clone(),
                                                                        )
                                                                        .icon(shell::menu_icon(
                                                                            "folder-git-2",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            if !templates.is_empty() {
                                                                menu = menu.separator().label(
                                                                    "模板工作树（本地开发）",
                                                                );
                                                                for (_, path, br, _) in templates {
                                                                    let o_g = owner_menu.clone();
                                                                    let o_o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp_g = path.clone();
                                                                    let wp_o = path.clone();
                                                                    let rm = rel_menu.clone();
                                                                    menu = menu
                                                                        .item(
                                                                            PopupMenuItem::new(
                                                                                format!(
                                                                                    "模板环境 · {br}"
                                                                                ),
                                                                            )
                                                                            .icon(shell::menu_icon(
                                                                                "git-branch",
                                                                            ))
                                                                            .on_click(
                                                                                move |_, w, cx| {
                                                                                    let _ = o_g
                                                                                        .update(
                                                                                            cx,
                                                                                            |v, cx| {
                                                                                                v.open_repo_worktree(
                                                                                                    cp.clone(),
                                                                                                    wp_g.clone(),
                                                                                                    w,
                                                                                                    cx,
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                },
                                                                            ),
                                                                        )
                                                                        .item(
                                                                            PopupMenuItem::new(
                                                                                "   ↳ 在运维中启动 / 执行命令",
                                                                            )
                                                                            .icon(shell::menu_icon(
                                                                                "play",
                                                                            ))
                                                                            .on_click(
                                                                                move |_, w, cx| {
                                                                                    let _ = o_o
                                                                                        .update(
                                                                                            cx,
                                                                                            |v, cx| {
                                                                                                v.open_ops_for_checkout(
                                                                                                    rm.clone(),
                                                                                                    wp_o.clone(),
                                                                                                    w,
                                                                                                    cx,
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                },
                                                                            ),
                                                                        );
                                                                }
                                                            }
                                                            if !reqs.is_empty() {
                                                                menu = menu
                                                                    .separator()
                                                                    .label("需求关联工作树");
                                                                for (_, path, br, _) in reqs {
                                                                    let tag = super::work::extract_req_from_worktree(br, path)
                                                                        .map(|(id, title)| format!("{id} · {title}"))
                                                                        .unwrap_or_else(|| br.clone());
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(format!(
                                                                            "{tag} ({br})"
                                                                        ))
                                                                        .icon(shell::menu_icon(
                                                                            "link",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            if !others.is_empty() {
                                                                menu = menu
                                                                    .separator()
                                                                    .label("其他工作树");
                                                                for (lbl, path, _, _) in others {
                                                                    let o = owner_menu.clone();
                                                                    let cp = co_primary.clone();
                                                                    let wp = path.clone();
                                                                    menu = menu.item(
                                                                        PopupMenuItem::new(
                                                                            lbl.clone(),
                                                                        )
                                                                        .icon(shell::menu_icon(
                                                                            "folder-open",
                                                                        ))
                                                                        .on_click(
                                                                            move |_, w, cx| {
                                                                                let _ = o.update(
                                                                                    cx,
                                                                                    |v, cx| {
                                                                                        v.open_repo_worktree(
                                                                                            cp.clone(),
                                                                                            wp.clone(),
                                                                                            w,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                );
                                                                            },
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                            menu.scrollable(true).max_h(px(360.))
                                                        }),
                                                ),
                                        )
                                    })
                                    .when_some(item.repo_tpl_path, |bar, tpl_path| {
                                        let rel_tpl = rel.clone();
                                        bar.child(
                                            Button::new(("bento-tpl", repo_key))
                                                .xsmall()
                                                .ghost()
                                                .icon(shell::icon("cpu").size(px(11.)))
                                                .label("模板")
                                                .tooltip(
                                                    "在运维中打开本地模板开发环境（.templates）",
                                                )
                                                .on_click(cx.listener(move |v, _, w, cx| {
                                                    cx.stop_propagation();
                                                    v.open_ops_for_checkout(
                                                        rel_tpl.clone(),
                                                        tpl_path.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        )
                                    }),
                    );
                row_el = row_el.child(v_flex().flex_1().min_w_0().child(card_inner));
            }
            repo_rows_el = repo_rows_el.child(row_el);
        }

        let repos_section = v_flex()
            .w_full()
            .gap_3()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        shell::icon("folder-git-2")
                            .size(px(15.))
                            .text_color(link_color),
                    )
                    .child(
                        div()
                            .text_size(crate::themes::type_scale(cx).title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("已登记仓库"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(crate::themes::type_scale(cx).compact)
                            .text_color(t.muted_foreground)
                            .child("点击卡片直达 Git"),
                    ),
            )
            .child(repo_rows_el);

        let canvas_bg = if dark {
            linear_gradient(
                180.,
                linear_color_stop(t.background, 0.0),
                linear_color_stop(shell::mix_hsla(t.background, t.sidebar, 0.7), 1.0),
            )
        } else {
            linear_gradient(
                180.,
                linear_color_stop(shell::mix_hsla(t.background, t.sidebar, 0.72), 0.0),
                linear_color_stop(shell::mix_hsla(t.sidebar, t.muted, 0.35), 1.0),
            )
        };

        let overview_backdrop = shell::backdrop_layer_for_preset(
            active_preset,
            crate::ui::prefs::backdrop_intensity(cx) * 2.25,
            t.background,
            0.22,
            0.0,
        );
        shell::panel(cx)
            .flex_1()
            .child(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .rounded_b(px(11.))
                    .bg(canvas_bg)
                    .when_some(overview_backdrop, |wrap, art| wrap.child(art))
                    .child(
                        div()
                            .id("bento-scroll")
                            .relative()
                            .size_full()
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .px_5()
                                    .py_4()
                                    .gap_5()
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .flex_shrink_0()
                                            .flex_wrap()
                                            .gap_4()
                                            .items_stretch()
                                            .child(docs_summary)
                                            .child(cicd_summary)
                                            .child(activity_summary),
                                    )
                                    .child(repos_section.flex_shrink_0()),
                            ),
                    ),
            )
            .into_any_element()
    }
}
