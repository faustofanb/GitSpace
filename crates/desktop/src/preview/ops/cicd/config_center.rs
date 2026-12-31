//! 统一 CI/CD 配置中心（4 分类收敛）：
//! 1. 环境与连接（多环境 + 多协议连接档案：SSH/HTTP API/Webhook/本地脚本 + 0600 凭据写入）
//! 2. 执行器与安全（并发/堆内存/保留份数/策略 + CI 自动推送保护总开关）
//! 3. 工具链 (mise)（Login Shell / mise 激活 + 探测状态 + 一键安装）
//! 4. 模板与脚本（重探/提取/YAML 导出导入 + 外部 Bash 脚本 + 本地 mise 任务）

use super::*;
use gitspace_workspace::{check_conf_0600, detect_toolchains, fix_conf_0600, upsert_conf_entries};

/// 弹窗字段输入句柄（单行 `InputState` 或多行 `EditorState`）。
#[derive(Clone)]
enum CfgFieldInput {
    Single(Entity<InputState>),
    Multi(Entity<EditorState>),
}

impl CfgFieldInput {
    fn read_string(&self, cx: &App) -> String {
        match self {
            Self::Single(i) => i.read(cx).value().to_string(),
            Self::Multi(e) => e.read(cx).value().to_string(),
        }
    }
}

/// 渲染带标签的单行或多行字段输入控件。
fn cfg_field_any(label: impl Into<SharedString>, input: &CfgFieldInput) -> Div {
    let body = match input {
        CfgFieldInput::Single(i) => Input::new(i).small().into_any_element(),
        CfgFieldInput::Multi(e) => Editor::new(e).h(px(76.)).into_any_element(),
    };
    v_flex()
        .w_full()
        .flex_1()
        .min_w_0()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child(label.into()),
        )
        .child(body)
}

/// 弹窗标准输入行。
fn cfg_field(label: impl Into<SharedString>, input: &Entity<InputState>) -> Div {
    v_flex()
        .w_full()
        .flex_1()
        .min_w_0()
        .flex_shrink_0()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child(label.into()),
        )
        .child(Input::new(input).small())
}

/// 统一配置中心分组卡片容器。
fn section_card(
    title: impl Into<SharedString>,
    desc: Option<&str>,
    extra: Option<AnyElement>,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let ts = crate::themes::type_scale(cx);
    v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .rounded(px(10.))
        .border_1()
        .border_color(t.border)
        .bg(shell::card_bg(cx))
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px_4()
                .py_3()
                .gap_3()
                .items_center()
                .border_b_1()
                .border_color(t.border.opacity(0.65))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.into()),
                        )
                        .when_some(desc, |c, d| {
                            c.child(
                                div()
                                    .text_size(ts.caption)
                                    .text_color(t.muted_foreground)
                                    .whitespace_normal()
                                    .child(d.to_owned()),
                            )
                        }),
                )
                .when_some(extra, |r, el| r.child(el)),
        )
}

/// 卡片内左右对齐设置行。
fn setting_row(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    last: bool,
    cx: &App,
) -> Div {
    let t = cx.theme();
    let ts = crate::themes::type_scale(cx);
    h_flex()
        .w_full()
        .px_4()
        .py_2p5()
        .gap_3()
        .items_center()
        .when(!last, |r| {
            r.border_b_1().border_color(t.border.opacity(0.45))
        })
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .whitespace_normal()
                        .child(desc.into()),
                ),
        )
        .child(div().flex_shrink_0().child(control))
}

/// 解析 `KEY=VALUE` 行列表（委托领域层纯解析器）。
fn parse_kv(raw: &str) -> BTreeMap<String, String> {
    gitspace_domain::cicd::dsl::parse_kv(raw)
}

/// 格式化 `BTreeMap` 为多行 `KEY=VALUE`。
fn fmt_kv(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 生成不重复的连接 ID。
fn next_conn_id(env: &EnvironmentProfile, prefix: &str) -> String {
    if !env.connections.iter().any(|c| c.id == prefix) {
        return prefix.to_owned();
    }
    for i in 2..999 {
        let cand = format!("{prefix}-{i}");
        if !env.connections.iter().any(|c| c.id == cand) {
            return cand;
        }
    }
    format!("{prefix}-new")
}

impl WorkspacePreview {
    /// 渲染统一 4 分类 CI/CD 配置中心。
    pub(super) fn render_cicd_config_center(
        &self,
        ops: &Ops,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = &ops.cicd;
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let active_sec = state.config_section;

        let nav_items = [
            (
                CicdConfigSection::Environments,
                "env",
                "server",
                "环境与连接",
            ),
            (CicdConfigSection::Runner, "runner", "cpu", "执行器与安全"),
            (
                CicdConfigSection::Toolchain,
                "toolchain",
                "wrench",
                "工具链 (mise)",
            ),
            (
                CicdConfigSection::TemplatesScripts,
                "templates",
                "square-terminal",
                "模板与脚本",
            ),
        ];

        let sidebar = v_flex()
            .w(px(204.))
            .h_full()
            .flex_shrink_0()
            .p_2p5()
            .gap_1()
            .border_r_1()
            .border_color(t.border)
            .bg(shell::pane_bg(cx))
            .child(
                div()
                    .px_2()
                    .pb_1p5()
                    .text_size(ts.micro)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.muted_foreground)
                    .child("CI/CD 配置中心"),
            )
            .children(nav_items.into_iter().map(|(sec, key, icon_name, label)| {
                let sel = active_sec == sec;
                h_flex()
                    .id(SharedString::from(format!("cfg-nav-{key}")))
                    .w_full()
                    .h(px(32.))
                    .px_2p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .bg(if sel {
                        t.primary.opacity(0.12)
                    } else {
                        transparent_black()
                    })
                    .when(!sel, |el| el.hover(|s| s.bg(t.list_hover)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if let Some(o) = &mut v.ops {
                            o.cicd.config_section = sec;
                        }
                        if sec == CicdConfigSection::Toolchain {
                            v.refresh_cicd_toolchains_async(false, w, cx);
                        }
                        cx.notify();
                    }))
                    .child(shell::icon(icon_name).size(px(13.)).text_color(if sel {
                        t.primary
                    } else {
                        t.muted_foreground
                    }))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(if sel {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if sel { t.primary } else { t.foreground })
                            .child(label),
                    )
            }));

        let content: Div = match active_sec {
            CicdConfigSection::Environments => self.render_cfg_environments(state, cx),
            CicdConfigSection::Runner => self.render_cfg_runner(state, cx),
            CicdConfigSection::Toolchain => self.render_cfg_toolchain(state, cx),
            CicdConfigSection::TemplatesScripts => self.render_cfg_templates_scripts(state, cx),
        };

        h_flex()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .child(sidebar)
            .child(
                div()
                    .id("cfg-content-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p_4()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .max_w(px(920.))
                            .gap_4()
                            .child(content),
                    ),
            )
            .into_any_element()
    }

    /// 分类 1：环境档案、外部 `0600` `.conf` 凭据安全管理、非密变量与多协议连接清单。
    fn render_cfg_environments(&self, state: &CicdState, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let busy = state.running;
        let envs = &state.config_v2.environments;
        let env_idx = state.config_env_idx.min(envs.len().saturating_sub(1));
        let mut col = v_flex().w_full().gap_4();

        // 环境选择条
        let env_bar = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(
                shell::segmented_wrap(cx).children(envs.iter().enumerate().map(|(i, e)| {
                    let sel = i == env_idx;
                    shell::segmented_item(SharedString::from(format!("cfg-env-{}", e.id)), sel, cx)
                        .gap_1()
                        .when(e.production, |el| {
                            el.child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(t.warning),
                            )
                        })
                        .child(e.name.clone())
                        .when(!sel, |el| {
                            el.on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.config_env_idx = i;
                                    cx.notify();
                                }
                            }))
                        })
                })),
            )
            .child(
                Button::new("cfg-env-add")
                    .xsmall()
                    .primary()
                    .icon(shell::icon("plus").size(px(11.)))
                    .label("新建环境…")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_add_env_dialog(w, cx))),
            )
            .when(envs.len() > 1, |row| {
                let del_env_name = envs.get(env_idx).map(|e| e.name.clone()).unwrap_or_default();
                let del_env_id = envs.get(env_idx).map(|e| e.id.clone()).unwrap_or_default();
                let del_conn_count = envs
                    .get(env_idx)
                    .map(|e| e.connections.len())
                    .unwrap_or(0);
                let del_is_prod = envs.get(env_idx).is_some_and(|e| e.production);
                let del_ws_key = self.workspace_key();
                row.child(
                    Button::new("cfg-env-del")
                        .xsmall()
                        .danger()
                        .label("删除当前环境")
                        .disabled(busy)
                        .on_click(cx.listener(move |_v, _, w, cx| {
                            let owner = cx.weak_entity();
                            let name = del_env_name.clone();
                            let eid = del_env_id.clone();
                            let tone = if del_is_prod {
                                shell::Tone::Danger
                            } else {
                                shell::Tone::Warning
                            };
                            let warn_text = if del_is_prod {
                                format!(
                                    "「{name}」为正式环境，包含 {del_conn_count} 条连接配置；删除后将立即写入磁盘且不可撤销。"
                                )
                            } else {
                                format!(
                                    "将删除环境「{name}」及其 {del_conn_count} 条连接配置并立即写入磁盘。"
                                )
                            };
                            w.open_alert_dialog(cx, move |dialog, _, cx| {
                                let o = owner.clone();
                                let target_id = eid.clone();
                                dialog
                                    .title(format!("确认删除环境 · {name}"))
                                    .width(px(480.))
                                    .child(shell::dialog_notice(
                                        "triangle-alert",
                                        warn_text.clone(),
                                        tone,
                                        cx,
                                    ))
                                    .footer(
                                        DialogFooter::new()
                                            .child(
                                                Button::new("cfg-env-del-cancel")
                                                    .small()
                                                    .label("取消")
                                                    .on_click(|_, w, cx| w.close_dialog(cx)),
                                            )
                                            .child(
                                                Button::new("cfg-env-del-confirm")
                                                    .small()
                                                    .danger()
                                                    .label("确认删除")
                                                    .on_click(move |_, w, cx| {
                                                        w.close_dialog(cx);
                                                        let _ = o.update(cx, |v, cx| {
                                                            if v.workspace_key() != del_ws_key {
                                                                return;
                                                            }
                                                            if let Some(o) = &mut v.ops
                                                                && o.cicd.config_v2.environments.len() > 1
                                                                && let Some(pos) = o
                                                                    .cicd
                                                                    .config_v2
                                                                    .environments
                                                                    .iter()
                                                                    .position(|e| e.id == target_id)
                                                            {
                                                                o.cicd.config_v2.environments.remove(pos);
                                                                if o.cicd.config_env_idx
                                                                    >= o.cicd.config_v2.environments.len()
                                                                {
                                                                    o.cicd.config_env_idx = 0;
                                                                }
                                                                if o.cicd.active_env
                                                                    >= o.cicd.config_v2.environments.len()
                                                                {
                                                                    o.cicd.active_env = 0;
                                                                }
                                                                v.persist_cicd_config_v2(
                                                                    "已删除部署环境",
                                                                    cx,
                                                                );
                                                            }
                                                        });
                                                    }),
                                            ),
                                    )
                            });
                        })),
                )
            });
        col = col.child(env_bar);

        let Some(env) = envs.get(env_idx) else {
            return col.child(shell::empty(
                "server",
                "暂无部署环境",
                "点击「新建环境…」添加。",
                cx,
            ));
        };

        // 1. 环境概览卡
        let overview_card = section_card(
            format!("环境档案 · {}", env.name),
            Some("区分测试与正式环境风险等级；任何明文凭据绝不写入 cicd-config.json。"),
            Some(
                Button::new("cfg-env-rename")
                    .xsmall()
                    .outline()
                    .label("重命名…")
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_rename_env_dialog(env_idx, w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        )
        .child(setting_row(
            "环境标识 (ID)",
            "流水线运行时通过 ${{ env.id }} 读取。",
            div()
                .text_xs()
                .font_family(t.mono_font_family.clone())
                .child(env.id.clone()),
            false,
            cx,
        ))
        .child(setting_row(
            "正式环境 (production)",
            "开启后发布按钮转为红色警示，并强制执行高风险二次确认。",
            Switch::new("cfg-env-prod")
                .checked(env.production)
                .disabled(busy)
                .on_click(cx.listener(move |v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops
                        && let Some(e) = o.cicd.config_v2.environments.get_mut(env_idx)
                    {
                        e.production = *on;
                    }
                    v.persist_cicd_config_v2("已更新正式环境标记", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "真实发布前要求显式审批",
            "开启后触发 ApprovalGate 或真实发布前需在弹窗中明确授权。",
            Switch::new("cfg-env-approval")
                .checked(env.require_approval)
                .disabled(busy)
                .on_click(cx.listener(move |v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops
                        && let Some(e) = o.cicd.config_v2.environments.get_mut(env_idx)
                    {
                        e.require_approval = *on;
                    }
                    v.persist_cicd_config_v2("已更新审批开关", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "强制校验凭据文件 0600 权限",
            "拒绝读取权限过宽的外部 .conf 文件，防止多用户主机泄露密钥。",
            Switch::new("cfg-env-0600")
                .checked(env.require_0600)
                .disabled(busy)
                .on_click(cx.listener(move |v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops
                        && let Some(e) = o.cicd.config_v2.environments.get_mut(env_idx)
                    {
                        e.require_0600 = *on;
                    }
                    v.persist_cicd_config_v2("已更新 0600 校验策略", cx);
                })),
            true,
            cx,
        ));
        col = col.child(overview_card);

        // 2. 外部 0600 凭据文件卡
        let conf_path = env
            .credentials_file
            .clone()
            .filter(|s| !s.trim().is_empty());
        let (conf_exists, conf_ok_0600) = match conf_path.as_deref() {
            Some(p) => {
                let pb = Path::new(p);
                (pb.is_file(), pb.is_file() && check_conf_0600(pb).is_ok())
            }
            None => (false, false),
        };
        let conf_fix_path = conf_path.clone();
        let creds_card = section_card(
            "外部凭据文件 (0600 .conf)",
            Some("所有 SSH 密码、sudo 密码及 HTTP API Token 仅通过 ${{ secrets.<KEY> }} 从此文件读取。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("cfg-conf-pick")
                            .xsmall()
                            .outline()
                            .label("选择 .conf…")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.pick_env_credentials_file(env_idx, w, cx);
                            })),
                    )
                    .child(
                        Button::new("cfg-conf-upsert")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("key").size(px(11.)))
                            .label("写入凭据键…")
                            .disabled(busy || conf_path.is_none())
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_upsert_secret_dialog(env_idx, w, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        )
        .child(setting_row(
            "文件路径",
            conf_path
                .clone()
                .unwrap_or_else(|| "尚未关联外部 .conf 文件".into()),
            h_flex()
                .gap_1p5()
                .when_some(conf_path.clone(), |r, _| {
                    r.child(shell::badge(
                        if !conf_exists {
                            "文件不存在"
                        } else if conf_ok_0600 {
                            "0600 正常"
                        } else {
                            "权限非 0600"
                        },
                        if !conf_exists {
                            shell::Tone::Warning
                        } else if conf_ok_0600 {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Danger
                        },
                        cx,
                    ))
                    .when(conf_exists && !conf_ok_0600, |rr| {
                        let fp = conf_fix_path.clone().unwrap_or_default();
                        rr.child(
                            Button::new("cfg-conf-fix")
                                .xsmall()
                                .outline()
                                .label("一键修复 0600")
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    match fix_conf_0600(Path::new(&fp)) {
                                        Ok(()) => {
                                            v.error = None;
                                            v.receipt = Some("已将凭据文件权限修复为 0600".into());
                                        }
                                        Err(e) => {
                                            v.error = Some(format!("修复 0600 失败 · {e}"));
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("cfg-conf-clear")
                            .xsmall()
                            .ghost()
                            .label("解除")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(e) = o.cicd.config_v2.environments.get_mut(env_idx)
                                {
                                    e.credentials_file = None;
                                }
                                v.persist_cicd_config_v2("已解除外部凭据文件绑定", cx);
                            })),
                    )
                }),
            true,
            cx,
        ));
        col = col.child(creds_card);

        // 3. 非敏感环境变量卡
        let vars_total = env.vars.len();
        let mut vars_card = section_card(
            format!("非敏感环境变量 ({vars_total})"),
            Some("供流水线步骤通过 ${{ env.vars.<KEY> }} 引用（禁止写入密码或令牌）。"),
            Some(
                Button::new("cfg-var-add")
                    .xsmall()
                    .outline()
                    .icon(shell::icon("plus").size(px(11.)))
                    .label("添加/修改…")
                    .disabled(busy)
                    .on_click(cx.listener(move |v, _, w, cx| {
                        v.open_add_env_var_dialog(env_idx, w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        if vars_total == 0 {
            vars_card = vars_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("暂无非敏感变量。"),
            );
        } else {
            for (vi, (k, val)) in env.vars.iter().enumerate() {
                let rm_k = k.clone();
                vars_card = vars_card.child(setting_row(
                    k.clone(),
                    val.clone(),
                    Button::new(SharedString::from(format!("cfg-var-rm-{k}")))
                        .xsmall()
                        .ghost()
                        .icon(shell::icon("trash").size(px(11.)))
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops
                                && let Some(e) = o.cicd.config_v2.environments.get_mut(env_idx)
                            {
                                e.vars.remove(&rm_k);
                            }
                            v.persist_cicd_config_v2("已删除环境变量", cx);
                        })),
                    vi + 1 == vars_total,
                    cx,
                ));
            }
        }
        for (alias, key) in &env.secret_bindings {
            vars_card = vars_card.child(
                div()
                    .px_4()
                    .py_1()
                    .text_xs()
                    .child(format!("凭据映射 · secrets.{alias} → {key}")),
            );
        }
        col = col.child(vars_card);

        // 4. 多协议连接档案卡
        let owner_conn = cx.weak_entity();
        let conn_total = env.connections.len();
        let mut conn_card = section_card(
            format!("多协议连接档案 ({conn_total})"),
            Some("同一环境可同时挂载 SSH 主机、HTTP API（如 OTA 上传网关）、Webhook 与本地脚本。"),
            Some(
                Button::new("cfg-conn-add")
                    .xsmall()
                    .primary()
                    .icon(shell::icon("plus").size(px(11.)))
                    .label("添加连接")
                    .disabled(busy)
                    .dropdown_menu(move |menu, _, _| {
                        let (o1, o2, o3, o4) = (
                            owner_conn.clone(),
                            owner_conn.clone(),
                            owner_conn.clone(),
                            owner_conn.clone(),
                        );
                        menu.item(PopupMenuItem::new("SSH / SCP 主机连接").on_click(
                            move |_, w, cx| {
                                let _ = o1.update(cx, |v, cx| {
                                    v.add_connection_and_edit(env_idx, 0, w, cx);
                                });
                            },
                        ))
                        .item(PopupMenuItem::new("HTTP API 连接（OTA/网关）").on_click(
                            move |_, w, cx| {
                                let _ = o2.update(cx, |v, cx| {
                                    v.add_connection_and_edit(env_idx, 1, w, cx);
                                });
                            },
                        ))
                        .item(
                            PopupMenuItem::new("Webhook 通知连接").on_click(move |_, w, cx| {
                                let _ = o3.update(cx, |v, cx| {
                                    v.add_connection_and_edit(env_idx, 2, w, cx);
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("本地兼容脚本连接").on_click(move |_, w, cx| {
                                let _ = o4.update(cx, |v, cx| {
                                    v.add_connection_and_edit(env_idx, 3, w, cx);
                                });
                            }),
                        )
                    })
                    .into_any_element(),
            ),
            cx,
        );
        if conn_total == 0 {
            conn_card = conn_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未添加连接档案，点击右上角「添加连接」创建。"),
            );
        } else {
            for (ci, conn) in env.connections.iter().enumerate() {
                let rm_cid = conn.id.clone();
                let ed_cid = conn.id.clone();
                conn_card = conn_card.child(setting_row(
                    format!("{}  ({})", conn.name, conn.id),
                    format!("{} · {}", conn.kind.label(), conn.kind.summary()),
                    h_flex()
                        .gap_1p5()
                        .child(shell::badge(conn.kind.label(), shell::Tone::Primary, cx))
                        .child(
                            Button::new(SharedString::from(format!("cfg-conn-edit-{}", conn.id)))
                                .xsmall()
                                .outline()
                                .label("编辑…")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_edit_connection_dialog(env_idx, ed_cid.clone(), w, cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("cfg-conn-rm-{}", conn.id)))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("trash").size(px(11.)))
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops
                                        && let Some(e) =
                                            o.cicd.config_v2.environments.get_mut(env_idx)
                                    {
                                        e.connections.retain(|c| c.id != rm_cid);
                                    }
                                    v.persist_cicd_config_v2("已删除连接档案", cx);
                                })),
                        ),
                    ci + 1 == conn_total,
                    cx,
                ));
            }
        }
        col.child(conn_card)
    }

    /// 分类 2：执行器资源预算、策略与推送权限总开关。
    fn render_cfg_runner(&self, state: &CicdState, cx: &mut Context<Self>) -> Div {
        let mono = cx.theme().mono_font_family.clone();
        let busy = state.running;
        let r = &state.config_v2.runner;

        let stepper = |id_pfx: &'static str,
                       val: usize,
                       min_v: usize,
                       max_v: usize,
                       step_v: usize,
                       suffix: &'static str,
                       apply: fn(&mut cicd_v2::RunnerConfig, usize),
                       cx: &mut Context<Self>| {
            let dec = val.saturating_sub(step_v).max(min_v);
            let inc = (val + step_v).min(max_v);
            h_flex()
                .gap_1()
                .items_center()
                .child(
                    Button::new(SharedString::from(format!("{id_pfx}-dec")))
                        .xsmall()
                        .outline()
                        .label("-")
                        .disabled(busy || val <= min_v)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                apply(&mut o.cicd.config_v2.runner, dec);
                            }
                            v.persist_cicd_config_v2("已更新执行器参数", cx);
                        })),
                )
                .child(
                    div()
                        .min_w(px(62.))
                        .text_center()
                        .text_xs()
                        .font_family(mono.clone())
                        .font_features(shell::tabular_figures())
                        .child(format!("{val}{suffix}")),
                )
                .child(
                    Button::new(SharedString::from(format!("{id_pfx}-inc")))
                        .xsmall()
                        .outline()
                        .label("+")
                        .disabled(busy || val >= max_v)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(o) = &mut v.ops {
                                apply(&mut o.cicd.config_v2.runner, inc);
                            }
                            v.persist_cicd_config_v2("已更新执行器参数", cx);
                        })),
                )
        };

        let res_card = section_card(
            "资源预算与三池并发上限",
            Some("构建、上传与远端部署各自独立限流：慢部署不再占用本机构建名额，16GB 本机建议构建并发 1–2。"),
            None,
            cx,
        )
        .child(setting_row(
            "并行构建数 (build_jobs)",
            "本地重构建/打包步骤（Command / ArchivePack）并发上限（推荐 1–2）。",
            stepper(
                "run-bj",
                r.build_jobs.clamp(1, 8),
                1,
                8,
                1,
                "",
                |c, v| c.build_jobs = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "并行上传数 (upload_jobs)",
            "SSH/SCP 独立上传池并发上限（1–6）。",
            stepper(
                "run-uj",
                r.upload_jobs.clamp(1, 6),
                1,
                6,
                1,
                "",
                |c, v| c.upload_jobs = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "并行部署数 (deploy_jobs)",
            "远端部署 / HTTP API / 脚本独立并发池上限（1–8，默认 4）。",
            stepper(
                "run-dj",
                r.deploy_jobs.clamp(1, 8),
                1,
                8,
                1,
                "",
                |c, v| c.deploy_jobs = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "单任务工作线程 (build_workers)",
            "传给构建器的线程数提示。",
            stepper(
                "run-bw",
                r.build_workers.clamp(1, 8),
                1,
                8,
                1,
                "",
                |c, v| c.build_workers = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "Node 堆内存上限 (node_heap_mb)",
            "写入 NODE_OPTIONS=--max-old-space-size。",
            stepper(
                "run-nh",
                r.node_heap_mb,
                1024,
                16384,
                1024,
                " MB",
                |c, v| c.node_heap_mb = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "JVM 堆内存上限 (jvm_heap_mb)",
            "传给 Maven/Gradle 构建器的 -Xmx 预算。",
            stepper(
                "run-jh",
                r.jvm_heap_mb,
                1024,
                8192,
                512,
                " MB",
                |c, v| c.jvm_heap_mb = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "低优先级后台构建 (nice)",
            "macOS 下使用 nice -n 10，避免桌面卡顿。",
            Switch::new("run-nice")
                .checked(r.background_nice)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.background_nice = *on;
                    }
                    v.persist_cicd_config_v2("已更新后台优先级设置", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "启用内容指纹构建缓存",
            "命中相同源码与参数时直接复用产物。",
            Switch::new("run-cache")
                .checked(r.use_cache)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.use_cache = *on;
                    }
                    v.persist_cicd_config_v2("已更新构建缓存设置", cx);
                })),
            true,
            cx,
        ));

        let policy_card = section_card(
            "默认调度策略与推送安全保护",
            Some("推送权限默认关闭，即使开启也始终受「人工验收保护」拦截。"),
            None,
            cx,
        )
        .child(setting_row(
            "默认快速失败 (fail_fast)",
            "任一节点失败立即中止其余在途节点（新建流水线默认继承）。",
            Switch::new("run-ff")
                .checked(r.fail_fast)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.fail_fast = *on;
                    }
                    v.persist_cicd_config_v2("已更新快速失败策略", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "主检出构建前自动拉取 (ff-only)",
            "使用主检出构建前尝试快进拉取远端（脏工作区或分叉安全拦截）。",
            Switch::new("run-pull")
                .checked(r.pull_before_primary_build)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.pull_before_primary_build = *on;
                    }
                    v.persist_cicd_config_v2("已更新主检出拉取策略", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "构建分支未提交变更策略",
            "可按单个节点在「编排 → 基本与源码」内覆写。",
            {
                let pols = [
                    DirtyPolicyV2::Fail,
                    DirtyPolicyV2::DiscardAndContinue,
                    DirtyPolicyV2::KeepAndBuild,
                ];
                let cur_idx = pols
                    .iter()
                    .position(|&p| p == r.dirty_branch_policy)
                    .unwrap_or(0);
                let owner_dirty = cx.weak_entity();
                shell::segmented_bar(
                    "run-dirty-seg",
                    &["直接失败", "丢弃继续", "保留构建"],
                    cur_idx,
                    move |ix, _, cx| {
                        let Some(&pol) = pols.get(ix) else { return };
                        let _ = owner_dirty.update(cx, |v, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.config_v2.runner.dirty_branch_policy = pol;
                            }
                            v.persist_cicd_config_v2("已更新脏工作区策略", cx);
                        });
                    },
                )
                .disabled(busy)
            },
            false,
            cx,
        ))
        .child(setting_row(
            "允许流水线自动 git commit && git push",
            "仅在节点显式勾选 VersionBump「自动推送」且关闭人工验收保护时生效；默认关闭。",
            h_flex()
                .gap_2()
                .items_center()
                .child(shell::badge(
                    if r.allow_ci_git_push {
                        "已授权"
                    } else {
                        "受保护拦截"
                    },
                    if r.allow_ci_git_push {
                        shell::Tone::Warning
                    } else {
                        shell::Tone::Success
                    },
                    cx,
                ))
                .child(
                    Switch::new("run-allow-push")
                        .checked(r.allow_ci_git_push)
                        .disabled(busy)
                        .on_click(cx.listener(|v, on: &bool, _, cx| {
                            if let Some(o) = &mut v.ops {
                                o.cicd.config_v2.runner.allow_ci_git_push = *on;
                            }
                            v.persist_cicd_config_v2(
                                if *on {
                                    "已开启 CI 自动推送总开关（仍受人工验收保护）"
                                } else {
                                    "已关闭 CI 自动推送总开关"
                                },
                                cx,
                            );
                        })),
                ),
            true,
            cx,
        ));

        let storage_card = section_card(
            "产物、日志存储与保留份数",
            Some("自定义目录留空时自动保存在当前工作区私有目录内，不污染业务仓库。"),
            None,
            cx,
        )
        .child(setting_row(
            "保留最近产物份数 (keep_runs)",
            "超过份数的历史产物目录自动轮转清理。",
            stepper(
                "run-kr",
                r.keep_runs.clamp(1, 30),
                1,
                30,
                1,
                " 份",
                |c, v| c.keep_runs = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "保留最近日志份数 (keep_logs)",
            "超过份数的历史日志目录自动轮转清理。",
            stepper(
                "run-kl",
                r.keep_logs.clamp(5, 100),
                5,
                100,
                5,
                " 份",
                |c, v| c.keep_logs = v,
                cx,
            ),
            false,
            cx,
        ))
        .child(setting_row(
            "自定义日志目录",
            r.log_dir.as_deref().unwrap_or("默认：工作区私有日志目录"),
            h_flex()
                .gap_1p5()
                .child(
                    Button::new("run-logdir-pick")
                        .xsmall()
                        .outline()
                        .label("选择…")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.pick_runner_dir(0, w, cx))),
                )
                .when(r.log_dir.is_some(), |b| {
                    b.child(
                        Button::new("run-logdir-clr")
                            .xsmall()
                            .ghost()
                            .label("恢复默认")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.config_v2.runner.log_dir = None;
                                }
                                v.persist_cicd_config_v2("已恢复默认日志目录", cx);
                            })),
                    )
                }),
            false,
            cx,
        ))
        .child(setting_row(
            "自定义产物目录",
            r.artifact_dir
                .as_deref()
                .unwrap_or("默认：工作区私有产物目录"),
            h_flex()
                .gap_1p5()
                .child(
                    Button::new("run-artdir-pick")
                        .xsmall()
                        .outline()
                        .label("选择…")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.pick_runner_dir(1, w, cx))),
                )
                .when(r.artifact_dir.is_some(), |b| {
                    b.child(
                        Button::new("run-artdir-clr")
                            .xsmall()
                            .ghost()
                            .label("恢复默认")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.config_v2.runner.artifact_dir = None;
                                }
                                v.persist_cicd_config_v2("已恢复默认产物目录", cx);
                            })),
                    )
                }),
            false,
            cx,
        ))
        .child(setting_row(
            "独立部署克隆根目录",
            r.deploy_repos_root.as_deref().unwrap_or("未配置（可选）"),
            h_flex()
                .gap_1p5()
                .child(
                    Button::new("run-deproot-pick")
                        .xsmall()
                        .outline()
                        .label("选择…")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.pick_runner_dir(2, w, cx))),
                )
                .when(r.deploy_repos_root.is_some(), |b| {
                    b.child(
                        Button::new("run-deproot-clr")
                            .xsmall()
                            .ghost()
                            .label("清除")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.config_v2.runner.deploy_repos_root = None;
                                }
                                v.persist_cicd_config_v2("已清除部署克隆根目录", cx);
                            })),
                    )
                }),
            true,
            cx,
        ));

        v_flex()
            .w_full()
            .gap_4()
            .child(res_card)
            .child(policy_card)
            .child(storage_card)
    }

    /// 后台异步探测工具链状态并回填快照（避免 `render()` 内阻塞执行 `stat` 或登录 Shell）。
    pub(in crate::preview) fn refresh_cicd_toolchains_async(
        &mut self,
        force: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ws_root) = self.workspace_root_path().map(Path::to_path_buf) else {
            return;
        };
        let Some(o) = &mut self.ops else { return };
        if o.cicd.probing_toolchains || (!force && o.cicd.cached_toolchains.is_some()) {
            return;
        }
        let tc = o.cicd.config.toolchain.clone();
        o.cicd.probing_toolchains = true;
        let task = cx.background_spawn(async move { detect_toolchains(&tc, &ws_root) });
        cx.spawn_in(w, async move |owner, cx| {
            let status = task.await;
            let _ = cx.update(|_, cx| {
                let _ = owner.update(cx, |v, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.probing_toolchains = false;
                        o.cicd.cached_toolchains = Some(status);
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// 分类 3：Login Shell 与 `mise` 工具链探测与一键安装。
    fn render_cfg_toolchain(&self, state: &CicdState, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let busy = state.running;
        let tc = &state.config_v2.runner.toolchain;
        let status_opt = state.cached_toolchains.as_ref();

        let opts_card = section_card(
            "工具链继承策略",
            Some("桌面端执行构建自动继承登录 Shell 环境并优先接入 mise shims。"),
            None,
            cx,
        )
        .child(setting_row(
            "继承登录 Shell 环境 (PATH / JAVA_HOME)",
            "解决从访达/Launchpad 启动桌面端时找不到 node / mvn / pnpm 的问题。",
            Switch::new("cfg-tc-login")
                .checked(tc.inherit_login_shell)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.toolchain.inherit_login_shell = *on;
                    }
                    v.persist_cicd_config_v2("已更新登录 Shell 继承开关", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "自动激活 mise 运行时",
            "在存在 mise.toml / .tool-versions 时自动按项目版本解析工具。",
            Switch::new("cfg-tc-mise")
                .checked(tc.use_mise_exec)
                .disabled(busy)
                .on_click(cx.listener(|v, on: &bool, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd.config_v2.runner.toolchain.use_mise_exec = *on;
                    }
                    v.persist_cicd_config_v2("已更新 mise 激活开关", cx);
                })),
            false,
            cx,
        ))
        .child(setting_row(
            "额外 PATH 目录",
            "手动追加自定义 SDK/工具 bin 目录（如 JDK 或 HBuilderX CLI）。",
            Button::new("cfg-tc-add-dir")
                .xsmall()
                .outline()
                .icon(shell::icon("plus").size(px(11.)))
                .label("添加目录…")
                .disabled(busy)
                .on_click(cx.listener(|v, _, w, cx| v.pick_toolchain_extra_dir(w, cx))),
            true,
            cx,
        ));

        let mut dirs_row = h_flex().w_full().gap_1p5().flex_wrap();
        for d in tc.extra_paths.iter() {
            let rm_d = d.clone();
            dirs_row = dirs_row.child(
                Button::new(SharedString::from(format!(
                    "cfg-tc-rm-{:x}",
                    shell::stable_key(d)
                )))
                .xsmall()
                .outline()
                .label(format!("× {d}"))
                .disabled(busy)
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(o) = &mut v.ops {
                        o.cicd
                            .config_v2
                            .runner
                            .toolchain
                            .extra_paths
                            .retain(|x| x != &rm_d);
                    }
                    v.persist_cicd_config_v2("已移除额外工具目录", cx);
                })),
            );
        }

        let mut detected_card = section_card(
            "当前生效工具链探测结果",
            Some("与实际流水线运行时保持同一解析环境。"),
            Some(
                Button::new("cfg-tc-rescan")
                    .xsmall()
                    .outline()
                    .disabled(state.probing_toolchains)
                    .label(if state.probing_toolchains {
                        "探测中…"
                    } else {
                        "重新探测"
                    })
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.refresh_cicd_toolchains_async(true, w, cx);
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        if let Some(status) = status_opt {
            let t_len = status.tools.len();
            for (i, tool) in status.tools.iter().enumerate() {
                let ok = tool.path.is_some();
                detected_card = detected_card.child(setting_row(
                    tool.name.clone(),
                    tool.path
                        .clone()
                        .unwrap_or_else(|| "未在生效 PATH 中找到".into()),
                    shell::badge(
                        tool.source.clone(),
                        if ok {
                            shell::Tone::Success
                        } else {
                            shell::Tone::Warning
                        },
                        cx,
                    ),
                    i + 1 == t_len,
                    cx,
                ));
            }
        } else {
            detected_card = detected_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child(if state.probing_toolchains {
                        "正在后台探测 Login Shell 与 mise 工具链…"
                    } else {
                        "尚未探测，点击右上角「重新探测」。"
                    }),
            );
        }

        let install_card = section_card(
            "mise 快捷安装",
            Some("安装过程自动切换至「战情」视图实时流式输出脱敏日志。"),
            Some(
                Button::new("cfg-mise-custom")
                    .xsmall()
                    .outline()
                    .label("自定义规格…")
                    .disabled(busy)
                    .on_click(cx.listener(|v, _, w, cx| v.open_custom_mise_install_dialog(w, cx)))
                    .into_any_element(),
            ),
            cx,
        )
        .child(
            h_flex().w_full().p_4().gap_2().flex_wrap().children(
                [
                    ("", "mise install（按项目配置）"),
                    ("node@20", "node@20"),
                    ("pnpm@latest", "pnpm@latest"),
                    ("java@21", "java@21"),
                    ("maven@3.9", "maven@3.9"),
                ]
                .into_iter()
                .enumerate()
                .map(|(mi, (spec, lbl))| {
                    Button::new(("cfg-mise-q", mi))
                        .xsmall()
                        .outline()
                        .label(lbl)
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.start_mise_install(spec.into(), cx);
                        }))
                }),
            ),
        );

        let _ = t;
        v_flex()
            .w_full()
            .gap_4()
            .child(opts_card)
            .when(!tc.extra_paths.is_empty(), |c| c.child(dirs_row))
            .child(detected_card)
            .child(install_card)
    }

    /// 分类 4：仓库自动探测、deploy/ 配置提取、YAML 导出导入、外置 Bash 脚本与 mise 任务。
    fn render_cfg_templates_scripts(&self, state: &CicdState, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let busy = state.running;

        let boot_card = section_card(
            "流水线探测与 YAML 便携导入导出",
            Some("导出至 .gitspace/pipelines/<id>.yaml 的定义不含任何明文密码或令牌，可安全入库版本管理。"),
            None,
            cx,
        )
        .child(
            h_flex()
                .w_full()
                .p_4()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("cfg-tpl-rescan")
                        .small()
                        .primary()
                        .icon(shell::icon("refresh-cw").size(px(12.)))
                        .label("增量探测新增仓库")
                        .tooltip("仅把新登记的仓库补充为 DAG 节点，完整保留既有编排与布局")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| v.rescan_cicd_targets(cx))),
                )
                .child(
                    Button::new("cfg-tpl-reset")
                        .small()
                        .danger()
                        .icon(shell::icon("rotate-ccw").size(px(12.)))
                        .label("重置默认 DAG…")
                        .tooltip("二次确认后按当前仓库清单重置全部流水线节点与连线")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.confirm_reset_cicd_pipelines(w, cx))),
                )
                .child(
                    Button::new("cfg-tpl-extract")
                        .small()
                        .outline()
                        .icon(shell::icon("download").size(px(12.)))
                        .label("从 deploy/ 提取连接与规则")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, _, cx| v.extract_deploy_config(cx))),
                )
                .child(
                    Button::new("cfg-tpl-export-yaml")
                        .small()
                        .outline()
                        .icon(shell::icon("file-code").size(px(12.)))
                        .label("导出当前流水线 YAML")
                        .on_click(cx.listener(|v, _, _, cx| v.export_active_pipeline_yaml(cx))),
                )
                .child(
                    Button::new("cfg-tpl-import-yaml")
                        .small()
                        .outline()
                        .icon(shell::icon("upload").size(px(12.)))
                        .label("导入流水线 YAML…")
                        .disabled(busy)
                        .on_click(cx.listener(|v, _, w, cx| v.import_pipeline_yaml_file(w, cx))),
                ),
        );

        let mut scripts_card = section_card(
            format!("外部独立 Bash 脚本 ({})", state.bash_scripts.len()),
            Some("兼容工作区既有发布脚本，支持静态发现、编辑、新建与脱敏受控执行。"),
            Some(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new("cfg-sc-rescan")
                            .xsmall()
                            .outline()
                            .label("重新扫描")
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(ws_root) =
                                    v.workspace_root_path().map(Path::to_path_buf)
                                    && let Some(o) = &mut v.ops
                                {
                                    o.cicd.bash_scripts = discover_bash_deploy_scripts(
                                        &ws_root,
                                        &o.cicd.config_v2.external_bash_scripts,
                                    );
                                    v.receipt = Some(format!(
                                        "已扫描到 {} 个外部 Bash 脚本",
                                        o.cicd.bash_scripts.len()
                                    ));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new("cfg-sc-new")
                            .xsmall()
                            .primary()
                            .icon(shell::icon("plus").size(px(11.)))
                            .label("新建脚本…")
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.open_create_bash_script_dialog(w, cx);
                            })),
                    )
                    .into_any_element(),
            ),
            cx,
        );
        if state.bash_scripts.is_empty() {
            scripts_card = scripts_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未发现外部 Bash 部署脚本。"),
            );
        } else {
            let s_len = state.bash_scripts.len();
            for (si, sc) in state.bash_scripts.iter().enumerate() {
                let p_edit = sc.path.clone();
                let p_run = sc.path.clone();
                let sk = shell::stable_key(&sc.path.display().to_string());
                scripts_card = scripts_card.child(setting_row(
                    sc.name.clone(),
                    format!("{} · {} 个参数", sc.path.display(), sc.flags.len()),
                    h_flex()
                        .gap_1p5()
                        .child(
                            Button::new(SharedString::from(format!("cfg-sc-edit-{sk:x}")))
                                .xsmall()
                                .outline()
                                .label("编辑")
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_bash_script_editor(p_edit.clone(), w, cx);
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("cfg-sc-run-{sk:x}")))
                                .xsmall()
                                .primary()
                                .label("运行")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    v.start_external_bash_script(p_run.clone(), Vec::new(), cx);
                                })),
                        ),
                    si + 1 == s_len,
                    cx,
                ));
            }
        }

        let mut mise_card = section_card(
            format!("本地 mise 任务 ({})", state.mise_tasks.tasks.len()),
            Some("扫描当前工作区 mise.toml 中声明的任务并直接受控执行。"),
            Some(
                Button::new("cfg-mise-scan")
                    .xsmall()
                    .outline()
                    .disabled(state.probing_mise_tasks)
                    .label(if state.probing_mise_tasks {
                        "扫描中…"
                    } else {
                        "扫描 mise 任务"
                    })
                    .on_click(cx.listener(|v, _, w, cx| {
                        let Some(ws_root) = v.workspace_root_path().map(Path::to_path_buf) else {
                            return;
                        };
                        let Some(o) = &mut v.ops else { return };
                        if o.cicd.probing_mise_tasks {
                            return;
                        }
                        let tc = o.cicd.config.toolchain.clone();
                        o.cicd.probing_mise_tasks = true;
                        cx.notify();
                        let task =
                            cx.background_spawn(async move { discover_mise_tasks(&ws_root, &tc) });
                        cx.spawn_in(w, async move |owner, cx| {
                            let snap = task.await;
                            let _ = cx.update(|_, cx| {
                                let _ = owner.update(cx, |v, cx| {
                                    if let Some(o) = &mut v.ops {
                                        let count = snap.tasks.len();
                                        o.cicd.probing_mise_tasks = false;
                                        o.cicd.mise_tasks = snap;
                                        v.receipt = Some(format!("已扫描到 {count} 个 mise 任务"));
                                        cx.notify();
                                    }
                                });
                            });
                        })
                        .detach();
                    }))
                    .into_any_element(),
            ),
            cx,
        );
        if state.mise_tasks.tasks.is_empty() {
            mise_card = mise_card.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(t.muted_foreground)
                    .child("尚未扫描到 mise 任务，点击右上角「扫描 mise 任务」。"),
            );
        } else {
            let m_len = state.mise_tasks.tasks.len();
            for (mi, tk) in state.mise_tasks.tasks.iter().enumerate() {
                let tn = tk.name.clone();
                mise_card = mise_card.child(setting_row(
                    tk.name.clone(),
                    if tk.description.trim().is_empty() {
                        "mise 任务".into()
                    } else {
                        tk.description.clone()
                    },
                    Button::new(SharedString::from(format!("cfg-mt-run-{}", tk.name)))
                        .xsmall()
                        .outline()
                        .label("运行")
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.start_mise_task(tn.clone(), Vec::new(), cx);
                        })),
                    mi + 1 == m_len,
                    cx,
                ));
            }
        }

        v_flex()
            .w_full()
            .gap_4()
            .child(boot_card)
            .child(scripts_card)
            .child(mise_card)
    }

    /// 弹窗：新建部署环境。
    fn open_add_env_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let id_in = cx.new(|cx| InputState::new(w, cx).placeholder("如 staging"));
        let name_in = cx.new(|cx| InputState::new(w, cx).placeholder("如 预发环境"));
        let prod_cell = std::rc::Rc::new(std::cell::Cell::new(false));
        let err_cell: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (ii, ni) = (id_in.clone(), name_in.clone());
            let (p_sw, p_ok) = (prod_cell.clone(), prod_cell.clone());
            let err_c = err_cell.clone();
            let o = owner.clone();
            let o_chk = owner.clone();
            let mut body = v_flex()
                .gap_2p5()
                .child(cfg_field("环境 ID", &id_in))
                .child(cfg_field("显示名称", &name_in))
                .child(
                    Checkbox::new("new-env-prod")
                        .label("标记为正式环境（高风险保护）")
                        .checked(prod_cell.get())
                        .on_click(move |on: &bool, w, cx| {
                            p_sw.set(*on);
                            let _ = o_chk.update(cx, |_, cx| cx.notify());
                            w.refresh();
                        }),
                );
            if let Some(err_text) = err_cell.borrow().as_ref() {
                body = body.child(shell::dialog_notice(
                    "circle-alert",
                    err_text.clone(),
                    shell::Tone::Danger,
                    cx,
                ));
            }
            dialog
                .title("新建部署环境")
                .width(px(480.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ne-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ne-ok")
                                .small()
                                .primary()
                                .label("创建")
                                .on_click(move |_, w, cx| {
                                    let id = ii.read(cx).value().trim().to_owned();
                                    let name = ni.read(cx).value().trim().to_owned();
                                    if id.is_empty() || name.is_empty() {
                                        *err_c.borrow_mut() =
                                            Some("环境 ID 与显示名称不能为空".to_owned());
                                        let _ = o.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                        return;
                                    }
                                    let dup = o
                                        .update(cx, |v, _| {
                                            v.ops.as_ref().is_some_and(|ops| {
                                                ops.cicd
                                                    .config_v2
                                                    .environments
                                                    .iter()
                                                    .any(|e| e.id == id)
                                            })
                                        })
                                        .unwrap_or(false);
                                    if dup {
                                        *err_c.borrow_mut() =
                                            Some(format!("环境 ID 「{id}」已存在，请使用其他标识"));
                                        let _ = o.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                        return;
                                    }
                                    *err_c.borrow_mut() = None;
                                    let production = p_ok.get();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config_v2.environments.push(
                                                EnvironmentProfile {
                                                    secret_bindings: BTreeMap::new(),
                                                    id,
                                                    name,
                                                    production,
                                                    require_approval: production,
                                                    credentials_file: None,
                                                    require_0600: true,
                                                    vars: BTreeMap::new(),
                                                    connections: Vec::new(),
                                                },
                                            );
                                            ops.cicd.config_env_idx =
                                                ops.cicd.config_v2.environments.len() - 1;
                                        }
                                        v.persist_cicd_config_v2("已新建部署环境", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：重命名部署环境。
    fn open_rename_env_dialog(&self, env_idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(env) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config_v2.environments.get(env_idx))
        else {
            return;
        };
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(env.name.clone()));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let ni = name_in.clone();
            let o = owner.clone();
            dialog
                .title("重命名部署环境")
                .width(px(440.))
                .child(cfg_field("环境名称", &name_in))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("re-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("re-ok")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let name = ni.read(cx).value().trim().to_owned();
                                    if name.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) =
                                                ops.cicd.config_v2.environments.get_mut(env_idx)
                                        {
                                            e.name = name;
                                        }
                                        v.persist_cicd_config_v2("已重命名环境", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 原生文件选择：绑定外部 `0600` 凭据文件（按 `expected_ws` 与 `env_id` 防错写）。
    fn pick_env_credentials_file(&self, env_idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(expected_ws) = self.workspace_key() else {
            return;
        };
        let Some(env_id) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config_v2.environments.get(env_idx))
            .map(|e| e.id.clone())
        else {
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择外部 0600 凭据文件 (.conf)".into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(p) = paths.into_iter().next()
            {
                let _ = cx.update(|_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        if v.workspace_key() != Some(expected_ws) {
                            return;
                        }
                        if let Some(o) = &mut v.ops
                            && let Some(e) = o
                                .cicd
                                .config_v2
                                .environments
                                .iter_mut()
                                .find(|e| e.id == env_id)
                        {
                            e.credentials_file = Some(p.display().to_string());
                        } else {
                            return;
                        }
                        v.persist_cicd_config_v2("已绑定外部凭据文件", cx);
                    });
                });
            }
        })
        .detach();
    }

    /// 原生目录选择：更新执行器存储路径（0=日志 / 1=产物 / 2=部署克隆根，按 `expected_ws` 防串写）。
    fn pick_runner_dir(&self, kind: u8, w: &mut Window, cx: &mut Context<Self>) {
        let Some(expected_ws) = self.workspace_key() else {
            return;
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择目录".into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(p) = paths.into_iter().next()
            {
                let display = p.display().to_string();
                let _ = cx.update(|_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        if v.workspace_key() != Some(expected_ws) {
                            return;
                        }
                        if let Some(o) = &mut v.ops {
                            match kind {
                                0 => o.cicd.config_v2.runner.log_dir = Some(display),
                                1 => o.cicd.config_v2.runner.artifact_dir = Some(display),
                                _ => o.cicd.config_v2.runner.deploy_repos_root = Some(display),
                            }
                        }
                        v.persist_cicd_config_v2("已更新存储目录", cx);
                    });
                });
            }
        })
        .detach();
    }

    /// 原生目录选择：追加工具链额外 PATH 目录。
    fn pick_toolchain_extra_dir(&self, w: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择工具链 bin 目录".into()),
        });
        let owner = cx.weak_entity();
        cx.spawn_in(w, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picker.await
                && let Some(p) = paths.into_iter().next()
            {
                let display = p.display().to_string();
                let _ = cx.update(|_, cx| {
                    let _ = owner.update(cx, |v, cx| {
                        if let Some(o) = &mut v.ops {
                            let list = &mut o.cicd.config_v2.runner.toolchain.extra_paths;
                            if !list.contains(&display) {
                                list.push(display);
                            }
                        }
                        v.persist_cicd_config_v2("已添加额外工具目录", cx);
                    });
                });
            }
        })
        .detach();
    }

    /// 弹窗：安全写入任意敏感凭据键值对至当前环境的 `0600` `.conf`（绝不写入 JSON）。
    fn open_upsert_secret_dialog(&self, env_idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(conf_path) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config_v2.environments.get(env_idx))
            .and_then(|e| e.credentials_file.clone())
            .filter(|s| !s.trim().is_empty())
        else {
            return;
        };
        let key_in =
            cx.new(|cx| InputState::new(w, cx).placeholder("例如 API_PASSWORD 或 OTA_TOKEN"));
        let val_in = cx.new(|cx| {
            InputState::new(w, cx)
                .masked(true)
                .placeholder("仅原子写入外部 0600 .conf，不会保存到 JSON")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (ki, vi) = (key_in.clone(), val_in.clone());
            let cp = conf_path.clone();
            let o = owner.clone();
            dialog
                .title("写入凭据键到 0600 .conf")
                .description(format!("目标文件：{conf_path}"))
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(cfg_field("凭据键名（字母/数字/下划线）", &key_in))
                        .child(cfg_field("凭据值（掩码输入，不回显）", &val_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("sec-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("sec-save")
                                .small()
                                .primary()
                                .label("安全写入")
                                .on_click(move |_, w, cx| {
                                    let k = ki.read(cx).value().trim().to_owned();
                                    let val = vi.read(cx).value().to_string();
                                    if k.is_empty() || val.is_empty() {
                                        return;
                                    }
                                    let mut map = BTreeMap::new();
                                    map.insert(k.clone(), val);
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        match upsert_conf_entries(Path::new(&cp), &map) {
                                            Ok(()) => {
                                                v.error = None;
                                                v.receipt = Some(format!(
                                                    "已将凭据键 {k} 安全写入 0600 .conf"
                                                ));
                                                if let Some(o) = &mut v.ops {
                                                    o.cicd.refresh_env_previews();
                                                }
                                            }
                                            Err(e) => {
                                                v.error = Some(format!("写入凭据失败 · {e}"));
                                            }
                                        }
                                        cx.notify();
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：新增或更新非敏感环境变量。
    fn open_add_env_var_dialog(&self, env_idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let key_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 APP_ENV_CODE"));
        let val_in = cx.new(|cx| InputState::new(w, cx).placeholder("非敏感变量值"));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (ki, vi) = (key_in.clone(), val_in.clone());
            let o = owner.clone();
            dialog
                .title("变量或凭据键映射")
                .width(px(480.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(cfg_field("变量名，或 secrets.逻辑名", &key_in))
                        .child(cfg_field(
                            "普通变量值或凭据文件键名，映射留空删除。禁止填密码",
                            &val_in,
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ev-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ev-ok")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let k = ki.read(cx).value().trim().to_owned();
                                    let val = vi.read(cx).value().trim().to_owned();
                                    if k.is_empty() {
                                        return;
                                    }
                                    let is_key = |s: &str| {
                                        s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                                    };
                                    if k.strip_prefix("secrets.").is_some_and(|alias| {
                                        alias.is_empty() || !is_key(alias) || !is_key(&val)
                                    }) {
                                        let _ = o.update(cx, |v, cx| {
                                            v.error = Some("映射只能填写凭据键名".into());
                                            cx.notify();
                                        });
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) =
                                                ops.cicd.config_v2.environments.get_mut(env_idx)
                                        {
                                            if let Some(alias) = k.strip_prefix("secrets.") {
                                                if val.is_empty() {
                                                    e.secret_bindings.remove(alias);
                                                } else {
                                                    e.secret_bindings.insert(alias.to_owned(), val);
                                                }
                                            } else {
                                                e.vars.insert(k, val);
                                            }
                                        }
                                        v.persist_cicd_config_v2("已保存环境变量", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：自定义 `mise` 安装规格。
    fn open_custom_mise_install_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let spec_in = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("如 node@20、java@21、maven@3.9（留空执行 mise install）")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let si = spec_in.clone();
            let o = owner.clone();
            dialog
                .title("使用 mise 安装工具")
                .width(px(480.))
                .child(cfg_field("工具规格", &spec_in))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("mc-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("mc-ok")
                                .small()
                                .primary()
                                .label("开始安装")
                                .on_click(move |_, w, cx| {
                                    let spec = si.read(cx).value().trim().to_owned();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        v.start_mise_install(spec, cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 添加一种新的多协议连接档案并立即打开编辑弹窗。
    fn add_connection_and_edit(
        &mut self,
        env_idx: usize,
        kind_code: u8,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_id = {
            let Some(ops) = &mut self.ops else { return };
            let Some(env) = ops.cicd.config_v2.environments.get_mut(env_idx) else {
                return;
            };
            let (prefix, name, kind) = match kind_code {
                0 => (
                    "ssh-default",
                    "SSH 主机",
                    ConnectionKind::SshHost(Box::default()),
                ),
                1 => (
                    "api-default",
                    "HTTP API",
                    ConnectionKind::HttpApi(cicd_v2::HttpApiConnectionSpec::default()),
                ),
                2 => (
                    "webhook-default",
                    "Webhook 通知",
                    ConnectionKind::Webhook(cicd_v2::WebhookConnectionSpec::default()),
                ),
                _ => (
                    "script-default",
                    "本地脚本",
                    ConnectionKind::LocalScript(cicd_v2::LocalScriptConnectionSpec::default()),
                ),
            };
            let id = next_conn_id(env, prefix);
            env.connections.push(ConnectionProfile {
                id: id.clone(),
                name: name.into(),
                kind,
            });
            id
        };
        self.persist_cicd_config_v2("已添加连接档案", cx);
        self.open_edit_connection_dialog(env_idx, new_id, w, cx);
    }

    /// 弹窗：按连接协议类型编辑连接档案（SSH 密码仅安全写入外部 `0600` `.conf`）。
    fn open_edit_connection_dialog(
        &self,
        env_idx: usize,
        conn_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((env_id, conf_file, conn)) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config_v2.environments.get(env_idx))
            .and_then(|e| {
                let c = e.find_connection(&conn_id)?.clone();
                Some((e.id.clone(), e.credentials_file.clone(), c))
            })
        else {
            return;
        };
        let id_in = cx.new(|cx| InputState::new(w, cx).default_value(conn.id.clone()));
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(conn.name.clone()));
        let mk_in = |w: &mut Window, cx: &mut Context<Self>, val: String, ph: &'static str| {
            CfgFieldInput::Single(
                cx.new(|cx| InputState::new(w, cx).default_value(val).placeholder(ph)),
            )
        };
        let mk_pw = |w: &mut Window, cx: &mut Context<Self>, ph: &'static str| {
            CfgFieldInput::Single(cx.new(|cx| InputState::new(w, cx).masked(true).placeholder(ph)))
        };
        let mk_ml = |w: &mut Window, cx: &mut Context<Self>, val: String, _ph: &'static str| {
            CfgFieldInput::Multi(
                cx.new(|cx| EditorState::new(w, cx).soft_wrap(true).default_value(val)),
            )
        };

        let mut fields: Vec<(&'static str, CfgFieldInput)> = Vec::new();
        let mut bools: Vec<(&'static str, std::rc::Rc<std::cell::Cell<bool>>)> = Vec::new();
        let tag = match &conn.kind {
            ConnectionKind::SshHost(s) => {
                fields.push((
                    "主机 IP 或域名",
                    mk_in(w, cx, s.host.clone(), "example.invalid"),
                ));
                fields.push(("端口", mk_in(w, cx, s.port.to_string(), "22")));
                fields.push(("SSH 用户名", mk_in(w, cx, s.user.clone(), "deployer")));
                fields.push((
                    "认证模式 (key / password)",
                    mk_in(
                        w,
                        cx,
                        match s.auth_mode {
                            cicd_v2::SshAuthModeV2::Key => "key",
                            cicd_v2::SshAuthModeV2::Password => "password",
                        }
                        .into(),
                        "key",
                    ),
                ));
                fields.push((
                    "私钥路径（可选）",
                    mk_in(
                        w,
                        cx,
                        s.ssh_key_path.clone().unwrap_or_default(),
                        "~/.ssh/id_ed25519",
                    ),
                ));
                fields.push((
                    "外部 .conf 前缀",
                    mk_in(w, cx, s.conf_prefix.clone(), "如 TEST / PROD"),
                ));
                fields.push((
                    "远端应用目录",
                    mk_in(w, cx, s.remote_app_dir.clone(), "/opt/app"),
                ));
                fields.push((
                    "远端暂存上传目录",
                    mk_in(w, cx, s.remote_upload_dir.clone(), "/tmp"),
                ));
                fields.push((
                    "远端部署脚本路径",
                    mk_in(w, cx, s.remote_script.clone(), "/opt/app/deploy.sh"),
                ));
                fields.push((
                    "远端脚本参数（空格分隔）",
                    mk_in(w, cx, s.remote_script_args.join(" "), "{target}"),
                ));
                fields.push((
                    "健康检查 URL（可选）",
                    mk_in(w, cx, s.health_check_url.clone().unwrap_or_default(), ""),
                ));
                fields.push((
                    "更新 SSH 密码（留空不改，仅写入 0600 .conf）",
                    mk_pw(w, cx, "留空保持原密码"),
                ));
                fields.push((
                    "更新 sudo 密码（留空不改，仅写入 0600 .conf）",
                    mk_pw(w, cx, "留空保持原密码"),
                ));
                bools.push((
                    "使用 sudo 执行远端脚本",
                    std::rc::Rc::new(std::cell::Cell::new(s.use_sudo)),
                ));
                bools.push((
                    "保留远端暂存包",
                    std::rc::Rc::new(std::cell::Cell::new(s.keep_uploaded_artifact)),
                ));
                "ssh"
            }
            ConnectionKind::HttpApi(h) => {
                fields.push((
                    "API 根地址 base_url",
                    mk_in(w, cx, h.base_url.clone(), "https://api.example.invalid"),
                ));
                fields.push(("超时秒数", mk_in(w, cx, h.timeout_secs.to_string(), "60")));
                fields.push((
                    "外部 .conf 前缀（可选）",
                    mk_in(w, cx, h.conf_prefix.clone(), "如 TEST"),
                ));
                fields.push((
                    "默认请求头 KEY=VALUE（可引用 ${{ secrets.* }}）",
                    mk_ml(w, cx, fmt_kv(&h.default_headers), "Accept=application/json"),
                ));
                bools.push((
                    "校验 TLS 证书 (verify_tls)",
                    std::rc::Rc::new(std::cell::Cell::new(h.verify_tls)),
                ));
                "http"
            }
            ConnectionKind::Webhook(wh) => {
                fields.push((
                    "Webhook URL",
                    mk_in(
                        w,
                        cx,
                        wh.url.clone(),
                        "https://hooks.example.invalid/notify",
                    ),
                ));
                fields.push(("HTTP 方法", mk_in(w, cx, wh.method.clone(), "POST")));
                fields.push(("超时秒数", mk_in(w, cx, wh.timeout_secs.to_string(), "60")));
                fields.push((
                    "默认请求头 KEY=VALUE",
                    mk_ml(
                        w,
                        cx,
                        fmt_kv(&wh.default_headers),
                        "Content-Type=application/json",
                    ),
                ));
                "webhook"
            }
            ConnectionKind::LocalScript(ls) => {
                fields.push(("本地脚本路径", mk_in(w, cx, ls.script_path.clone(), "")));
                fields.push((
                    "默认参数（空格分隔）",
                    mk_in(w, cx, ls.default_args.join(" "), ""),
                ));
                "script"
            }
        };

        let owner = cx.weak_entity();
        let (old_preflight_cmd, old_health_timeout_secs, old_ops) = match &conn.kind {
            ConnectionKind::SshHost(s) => (
                s.preflight_cmd.clone(),
                s.health_timeout_secs,
                s.remote_ops.clone(),
            ),
            _ => (None, 120, cicd_v2::RemoteOpsTemplatesV2::default()),
        };
        let err_cell: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let mut inner = v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .gap_2()
                        .child(cfg_field("连接 ID", &id_in))
                        .child(cfg_field("显示名称", &name_in)),
                );
            if let Some(err_text) = err_cell.borrow().as_ref() {
                inner = inner.child(shell::dialog_notice(
                    "circle-alert",
                    err_text.clone(),
                    shell::Tone::Danger,
                    cx,
                ));
            }
            for (lbl, inp) in &fields {
                inner = inner.child(cfg_field_any(*lbl, inp));
            }
            for (bi, (lbl, cell)) in bools.iter().enumerate() {
                let cc = cell.clone();
                let o_chk = owner.clone();
                inner = inner.child(
                    div().w_full().min_w_0().flex_shrink_0().child(
                        Checkbox::new(SharedString::from(format!("conn-bool-{tag}-{bi}")))
                            .label(*lbl)
                            .checked(cell.get())
                            .on_click(move |on: &bool, w, cx| {
                                cc.set(*on);
                                let _ = o_chk.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            }),
                    ),
                );
            }
            let form = div()
                .id("edit-conn-scroll")
                .w_full()
                .max_h(px(500.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .pr_1()
                .child(inner);
            let (o, ii, ni) = (owner.clone(), id_in.clone(), name_in.clone());
            let (fs, bs) = (fields.clone(), bools.clone());
            let old_cid = conn_id.clone();
            let cf = conf_file.clone();
            let eid = env_id.clone();
            let ops_tpl = old_ops.clone();
            let preflight_keep = old_preflight_cmd.clone();
            let health_timeout_keep = old_health_timeout_secs;
            let err_c = err_cell.clone();

            dialog
                .title(format!("编辑连接 · {}", conn.kind.label()))
                .width(px(640.))
                .child(form)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("conn-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("conn-save")
                                .small()
                                .primary()
                                .label("保存连接")
                                .on_click(move |_, w, cx| {
                                    let new_id = ii.read(cx).value().trim().to_owned();
                                    let new_name = ni.read(cx).value().trim().to_owned();
                                    if new_id.is_empty() || new_name.is_empty() {
                                        *err_c.borrow_mut() =
                                            Some("连接 ID 与显示名称不能为空".to_owned());
                                        let _ = o.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                        return;
                                    }
                                    if new_id != old_cid {
                                        let dup = o
                                            .update(cx, |v, _| {
                                                v.ops
                                                    .as_ref()
                                                    .and_then(|ops| {
                                                        ops.cicd
                                                            .config_v2
                                                            .environments
                                                            .get(env_idx)
                                                    })
                                                    .is_some_and(|e| {
                                                        e.connections
                                                            .iter()
                                                            .any(|x| x.id == new_id)
                                                    })
                                            })
                                            .unwrap_or(false);
                                        if dup {
                                            *err_c.borrow_mut() = Some(format!(
                                                "连接 ID 「{new_id}」已存在，请使用其他标识"
                                            ));
                                            let _ = o.update(cx, |_, cx| cx.notify());
                                            w.refresh();
                                            return;
                                        }
                                    }
                                    *err_c.borrow_mut() = None;
                                    let fval = |i: usize| -> String {
                                        fs.get(i)
                                            .map(|(_, e)| e.read_string(cx))
                                            .unwrap_or_default()
                                    };
                                    let bval = |i: usize| -> bool {
                                        bs.get(i).is_some_and(|(_, c)| c.get())
                                    };
                                    let opt_s = |i: usize| -> Option<String> {
                                        let s = fval(i);
                                        let t = s.trim();
                                        (!t.is_empty()).then(|| t.to_owned())
                                    };
                                    let (new_kind, maybe_pw_sync) = match tag {
                                        "ssh" => {
                                            let ssh_spec = cicd_v2::SshConnectionSpec {
                                                host: fval(0).trim().to_owned(),
                                                port: fval(1).trim().parse().unwrap_or(22),
                                                user: fval(2).trim().to_owned(),
                                                auth_mode: if fval(3).trim() == "password" {
                                                    cicd_v2::SshAuthModeV2::Password
                                                } else {
                                                    cicd_v2::SshAuthModeV2::Key
                                                },
                                                ssh_key_path: opt_s(4),
                                                conf_prefix: fval(5).trim().to_owned(),
                                                remote_app_dir: fval(6).trim().to_owned(),
                                                remote_upload_dir: {
                                                    let u = fval(7).trim().to_owned();
                                                    if u.is_empty() { "/tmp".into() } else { u }
                                                },
                                                remote_script: fval(8).trim().to_owned(),
                                                remote_script_args: split_argv(&fval(9)),
                                                preflight_cmd: preflight_keep.clone(),
                                                health_check_url: opt_s(10),
                                                health_timeout_secs: health_timeout_keep,
                                                use_sudo: bval(0),
                                                keep_uploaded_artifact: bval(1),
                                                remote_ops: ops_tpl.clone(),
                                            };
                                            let ssh_pw = opt_s(11);
                                            let sudo_pw = opt_s(12);
                                            let pw_sync = if ssh_pw.is_some() || sudo_pw.is_some() {
                                                Some((
                                                    ssh_spec.clone(),
                                                    EnvServerCredentials {
                                                        ssh_password: ssh_pw,
                                                        sudo_password: sudo_pw,
                                                        ssh_key_path: ssh_spec.ssh_key_path.clone(),
                                                    },
                                                ))
                                            } else {
                                                None
                                            };
                                            (ConnectionKind::SshHost(Box::new(ssh_spec)), pw_sync)
                                        }
                                        "http" => (
                                            ConnectionKind::HttpApi(cicd_v2::HttpApiConnectionSpec {
                                                base_url: fval(0).trim().to_owned(),
                                                timeout_secs: fval(1).trim().parse().unwrap_or(60),
                                                conf_prefix: fval(2).trim().to_owned(),
                                                default_headers: parse_kv(&fval(3)),
                                                verify_tls: bval(0),
                                            }),
                                            None,
                                        ),
                                        "webhook" => (
                                            ConnectionKind::Webhook(cicd_v2::WebhookConnectionSpec {
                                                url: fval(0).trim().to_owned(),
                                                method: {
                                                    let m = fval(1).trim().to_ascii_uppercase();
                                                    if m.is_empty() { "POST".into() } else { m }
                                                },
                                                timeout_secs: fval(2).trim().parse().unwrap_or(60),
                                                default_headers: parse_kv(&fval(3)),
                                            }),
                                            None,
                                        ),
                                        _ => (
                                            ConnectionKind::LocalScript(
                                                cicd_v2::LocalScriptConnectionSpec {
                                                    script_path: fval(0).trim().to_owned(),
                                                    default_args: split_argv(&fval(1)),
                                                },
                                            ),
                                            None,
                                        ),
                                    };
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) =
                                                ops.cicd.config_v2.environments.get_mut(env_idx)
                                            && let Some(c) =
                                                e.connections.iter_mut().find(|x| x.id == old_cid)
                                        {
                                            let renamed = new_id != old_cid;
                                            c.id = new_id.clone();
                                            c.name = new_name;
                                            c.kind = new_kind;
                                            if renamed {
                                                for pipe in &mut ops.cicd.config_v2.pipelines {
                                                    for job in &mut pipe.jobs {
                                                        for step in &mut job.steps {
                                                            match &mut step.kind {
                                                                StepKind::SshUpload(u)
                                                                    if u.connection_id
                                                                        == old_cid =>
                                                                {
                                                                    u.connection_id =
                                                                        new_id.clone();
                                                                }
                                                                StepKind::SshExec(s)
                                                                    if s.connection_id
                                                                        == old_cid =>
                                                                {
                                                                    s.connection_id =
                                                                        new_id.clone();
                                                                }
                                                                StepKind::HttpRequest(h)
                                                                    if h.connection_id
                                                                        .as_deref()
                                                                        == Some(
                                                                            old_cid.as_str(),
                                                                        ) =>
                                                                {
                                                                    h.connection_id =
                                                                        Some(new_id.clone());
                                                                }
                                                                StepKind::LocalScript(l)
                                                                    if l.connection_id
                                                                        .as_deref()
                                                                        == Some(
                                                                            old_cid.as_str(),
                                                                        ) =>
                                                                {
                                                                    l.connection_id =
                                                                        Some(new_id.clone());
                                                                }
                                                                _ => {}
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        let mut msg = "已保存连接档案".to_owned();
                                        if let Some((ssh_v2, creds)) = maybe_pw_sync {
                                            if let Some(ref cp) = cf {
                                                let v1_srv = ServerSshConfig {
                                                    host: ssh_v2.host,
                                                    port: ssh_v2.port,
                                                    user: ssh_v2.user,
                                                    auth_mode: match ssh_v2.auth_mode {
                                                        cicd_v2::SshAuthModeV2::Key => {
                                                            SshAuthMode::Key
                                                        }
                                                        cicd_v2::SshAuthModeV2::Password => {
                                                            SshAuthMode::Password
                                                        }
                                                    },
                                                    ssh_key_path: ssh_v2.ssh_key_path,
                                                    use_sudo: ssh_v2.use_sudo,
                                                    conf_prefix: ssh_v2.conf_prefix.clone(),
                                                    remote_app_dir: ssh_v2.remote_app_dir,
                                                    remote_upload_dir: ssh_v2.remote_upload_dir,
                                                    keep_uploaded_artifact: ssh_v2
                                                        .keep_uploaded_artifact,
                                                    remote_script: ssh_v2.remote_script,
                                                    remote_script_args: ssh_v2.remote_script_args,
                                                    preflight_cmd: ssh_v2.preflight_cmd,
                                                    health_check_url: ssh_v2.health_check_url,
                                                    health_timeout_secs: ssh_v2.health_timeout_secs,
                                                    remote_ops: Default::default(),
                                                };
                                                let pfx = normalize_conf_prefix(
                                                    &ssh_v2.conf_prefix,
                                                    &eid,
                                                );
                                                if let Err(err) = sync_env_to_conf(
                                                    Path::new(cp),
                                                    &pfx,
                                                    &v1_srv,
                                                    &creds,
                                                    true,
                                                ) {
                                                    v.error =
                                                        Some(format!("同步密码到 .conf 失败 · {err}"));
                                                } else {
                                                    msg = "已保存连接档案并安全写入 0600 .conf"
                                                        .into();
                                                }
                                            } else {
                                                v.error = Some(
                                                    "未绑定外部 .conf 文件，密码未写入（请先绑定 .conf）"
                                                        .into(),
                                                );
                                            }
                                        }
                                        v.persist_cicd_config_v2(&msg, cx);
                                    });
                                }),
                        ),
                )
        });
    }
}
