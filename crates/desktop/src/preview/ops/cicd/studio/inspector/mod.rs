//! DAG「编排」视图右侧属性检查器（Inspector）：
//! 支持节点基本属性与源码绑定、步骤拖拽排序与全 10 种类型化参数编辑、
//! 与画布实时双向同步的依赖防环勾选、具名产物与流水线概览管理。
//! 本组件严禁包含任何运行日志视图（日志统一由「战情」视图承载）。

mod dialogs;
mod job_tabs;

use super::*;

/// 步骤列表拖拽排序载荷。
#[derive(Clone, Debug)]
pub(super) struct DraggedStep {
    pub(super) job_id: String,
    pub(super) step_idx: usize,
}

/// 拖拽步骤时的轻量悬浮预览视图。
pub(super) struct DraggedStepPreview {
    pub(super) name: String,
    pub(super) kind_label: &'static str,
}

impl Render for DraggedStepPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        h_flex()
            .px_2p5()
            .py_1p5()
            .gap_1p5()
            .items_center()
            .rounded(px(7.))
            .border_1()
            .border_color(t.primary.opacity(0.6))
            .bg(t.popover)
            .shadow_md()
            .child(shell::badge(self.kind_label, shell::Tone::Primary, cx))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.name.clone()),
            )
    }
}

type StepKindPreset = (&'static str, &'static str, fn() -> StepKind);

/// 可添加到 DAG 节点中的全部 10 种类型化步骤元数据。
const ALL_STEP_KINDS: [StepKindPreset; 10] = [
    ("git_checkout", "Git 检出与源码准备", || {
        StepKind::GitCheckout(cicd_v2::GitCheckoutStep::default())
    }),
    ("command", "命令执行 (argv)", || {
        StepKind::Command(cicd_v2::CommandStep::default())
    }),
    ("version_bump", "版本升位（默认关闭）", || {
        StepKind::VersionBump(cicd_v2::VersionBumpStep::default())
    }),
    ("archive_pack", "归档打包 (ZIP / WGT)", || {
        StepKind::ArchivePack(cicd_v2::ArchivePackStep::default())
    }),
    ("artifact_verify", "制品校验与 JSON 断言", || {
        StepKind::ArtifactVerify(cicd_v2::ArtifactVerifyStep::default())
    }),
    ("ssh_upload", "SSH/SCP 上传暂存", || {
        StepKind::SshUpload(cicd_v2::SshUploadStep::default())
    }),
    ("ssh_exec", "SSH 远端执行与健康检查", || {
        StepKind::SshExec(cicd_v2::SshExecStep::default())
    }),
    ("http_request", "HTTP 请求 / 上传 / 断言", || {
        StepKind::HttpRequest(cicd_v2::HttpRequestStep::default())
    }),
    ("approval_gate", "人工审批闸门", || {
        StepKind::ApprovalGate(cicd_v2::ApprovalGateStep::default())
    }),
    ("local_script", "本地脚本 / mise 任务", || {
        StepKind::LocalScript(cicd_v2::LocalScriptStep::default())
    }),
];

/// 单行文本列表解析为非空 `Vec<String>`（忽略空行）。
pub(super) fn parse_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 行式字段先检查再转换，禁止通过 filter_map 静默丢弃输入。
pub(super) fn check_http_fields(get: impl Fn(usize) -> String) -> Result<(), String> {
    for (idx, label) in [
        (3, "请求头"),
        (7, "响应提取"),
        (8, "表单字段"),
        (9, "文件字段"),
    ] {
        let mut seen = std::collections::BTreeSet::new();
        for (i, raw) in get(idx)
            .lines()
            .enumerate()
            .filter(|(_, s)| !s.trim().is_empty())
        {
            let key = raw.split_once('=').map(|(k, _)| k.trim()).unwrap_or("");
            let normalized = if idx == 3 {
                key.to_ascii_lowercase()
            } else {
                key.to_owned()
            };
            if key.is_empty() || !seen.insert(normalized) {
                return Err(format!("{label} 第 {} 行缺少键值或键重复", i + 1));
            }
        }
    }
    if parse_json_assertions(&get(6)).len() != parse_lines(&get(6)).len()
        || parse_extract_outputs(&get(7)).len() != parse_lines(&get(7)).len()
    {
        return Err("请核对 JSON 断言和输出路径格式".into());
    }
    for (idx, label) in [(5, "状态码"), (10, "轮询")] {
        let raw = get(idx);
        if raw.trim().is_empty() {
            continue;
        }
        let count = raw
            .split([',', '，', ' '])
            .filter(|s| !s.trim().is_empty())
            .count();
        if count == 0 || parse_u16_csv(&raw).len() != count || idx == 10 && count < 2 {
            return Err(format!("{label} 中含无效数值或缺少时间参数"));
        }
    }
    Ok(())
}

/// 解析逗号分隔的 `u16` HTTP 状态码列表。
pub(super) fn parse_u16_csv(raw: &str) -> Vec<u16> {
    raw.split([',', '，', ' '])
        .map(str::trim)
        .filter_map(|s| s.parse::<u16>().ok())
        .collect()
}

/// 解析逗号分隔字符串列表。
pub(super) fn parse_csv(raw: &str) -> Vec<String> {
    raw.split([',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 解析 `KEY=VALUE` 行列表为有序 `BTreeMap`。
pub(super) fn parse_kv_lines(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                out.insert(key.to_owned(), v.trim().to_owned());
            }
        }
    }
    out
}

/// 格式化 `BTreeMap` 为 `KEY=VALUE` 多行文本。
pub(super) fn format_kv_lines(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 解析 JSON 断言简写行：
/// - `path exists`
/// - `path not_exists`
/// - `path non_empty`
/// - `path == value`
/// - `path in a,b,c`
pub(super) fn parse_json_assertions(raw: &str) -> Vec<cicd_v2::JsonAssertion> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if let Some((path, val)) = s.split_once("==") {
            out.push(cicd_v2::JsonAssertion {
                path: path.trim().to_owned(),
                op: cicd_v2::JsonAssertOp::Equals(val.trim().to_owned()),
            });
        } else if let Some((path, rest)) = s.split_once(" in ") {
            out.push(cicd_v2::JsonAssertion {
                path: path.trim().to_owned(),
                op: cicd_v2::JsonAssertOp::In(parse_csv(rest)),
            });
        } else if let Some(path) = s.strip_suffix(" exists") {
            out.push(cicd_v2::JsonAssertion {
                path: path.trim().to_owned(),
                op: cicd_v2::JsonAssertOp::Exists,
            });
        } else if let Some(path) = s.strip_suffix(" not_exists") {
            out.push(cicd_v2::JsonAssertion {
                path: path.trim().to_owned(),
                op: cicd_v2::JsonAssertOp::NotExists,
            });
        } else if let Some(path) = s.strip_suffix(" non_empty") {
            out.push(cicd_v2::JsonAssertion {
                path: path.trim().to_owned(),
                op: cicd_v2::JsonAssertOp::NonEmpty,
            });
        }
    }
    out
}

/// 格式化 JSON 断言为可读多行简写。
pub(super) fn format_json_assertions(items: &[cicd_v2::JsonAssertion]) -> String {
    items
        .iter()
        .map(|a| match &a.op {
            cicd_v2::JsonAssertOp::Exists => format!("{} exists", a.path),
            cicd_v2::JsonAssertOp::NotExists => format!("{} not_exists", a.path),
            cicd_v2::JsonAssertOp::NonEmpty => format!("{} non_empty", a.path),
            cicd_v2::JsonAssertOp::Equals(v) => format!("{} == {v}", a.path),
            cicd_v2::JsonAssertOp::In(vs) => format!("{} in {}", a.path, vs.join(",")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 解析 HTTP 提取行，非敏感输出可追加环境缺省值。重复环境和无效输入由行数检查阻止保存。
pub(super) fn parse_extract_outputs(raw: &str) -> Vec<cicd_v2::HttpExtractOutput> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let s = line.trim();
        let Some((k, v)) = s.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() || val.is_empty() {
            continue;
        }
        let (secret, json_path) = if let Some(rest) = val.strip_prefix("secret:") {
            (true, rest.trim())
        } else {
            (false, val)
        };
        let mut fields = json_path.split(" | ");
        let json_path = fields.next().unwrap_or_default().trim();
        let mut fallback_by_env = std::collections::BTreeMap::new();
        let valid = fields.all(|field| {
            let Some((env, value)) = field.split_once('=') else {
                return false;
            };
            !secret
                && !env.trim().is_empty()
                && !value.trim().is_empty()
                && fallback_by_env
                    .insert(env.trim().to_owned(), value.trim().to_owned())
                    .is_none()
        });
        if valid && !json_path.is_empty() {
            out.push(cicd_v2::HttpExtractOutput {
                output_key: key.to_owned(),
                json_path: json_path.to_owned(),
                fallback_by_env,
                secret,
            });
        }
    }
    out
}

/// 格式化 HTTP 提取规则行。
pub(super) fn format_extract_outputs(items: &[cicd_v2::HttpExtractOutput]) -> String {
    items
        .iter()
        .map(|x| {
            if x.secret {
                format!("{}=secret:{}", x.output_key, x.json_path)
            } else {
                let mut line = format!("{}={}", x.output_key, x.json_path);
                for (env, value) in &x.fallback_by_env {
                    line.push_str(&format!(" | {env}={value}"));
                }
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 解析归档 JSON 清洗规则行：`relative_path | delete:a,b | require:c,d`。
pub(super) fn parse_json_transforms(raw: &str) -> Vec<cicd_v2::ArchiveJsonTransform> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        let mut parts = s.split('|').map(str::trim);
        let Some(rel) = parts.next().filter(|r| !r.is_empty()) else {
            continue;
        };
        let mut delete_paths = Vec::new();
        let mut required_paths = Vec::new();
        for p in parts {
            if let Some(rest) = p.strip_prefix("delete:") {
                delete_paths.extend(parse_csv(rest));
            } else if let Some(rest) = p.strip_prefix("require:") {
                required_paths.extend(parse_csv(rest));
            }
        }
        out.push(cicd_v2::ArchiveJsonTransform {
            relative_path: rel.to_owned(),
            delete_paths,
            required_paths,
        });
    }
    out
}

/// 格式化归档 JSON 清洗规则。
pub(super) fn format_json_transforms(items: &[cicd_v2::ArchiveJsonTransform]) -> String {
    items
        .iter()
        .map(|x| {
            let mut segs = vec![x.relative_path.clone()];
            if !x.delete_paths.is_empty() {
                segs.push(format!("delete:{}", x.delete_paths.join(",")));
            }
            if !x.required_paths.is_empty() {
                segs.push(format!("require:{}", x.required_paths.join(",")));
            }
            segs.join(" | ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 步骤单行摘要文本（不展示敏感信息）。
pub(super) fn step_summary_line(step: &StepSpec) -> String {
    match &step.kind {
        StepKind::GitCheckout(g) => format!(
            "拉取: {} · 脏策略: {}",
            match g.pull_before_build {
                Some(true) => "开启",
                Some(false) => "关闭",
                None => "继承",
            },
            g.dirty_policy.map_or("继承", DirtyPolicyV2::label)
        ),
        StepKind::Command(c) => {
            let mut summary = if c.argv.is_empty() {
                "尚未填写命令 argv".into()
            } else {
                c.argv.join(" ")
            };
            if let Some(mb) = c.node_heap_override_mb {
                summary.push_str(&format!(" · Node堆覆写={mb}MB"));
            }
            if let Some(w) = c.workers_override {
                summary.push_str(&format!(" · 并发覆写={w}"));
            }
            if let Some(bg) = c.background_io_override {
                summary.push_str(if bg {
                    " · 后台IO=开"
                } else {
                    " · 后台IO=关"
                });
            }
            summary
        }
        StepKind::VersionBump(v) => format!(
            "{} · patch={} code={} · push={}",
            v.file_path, v.bump_patch, v.bump_code, v.auto_commit_push
        ),
        StepKind::ArchivePack(a) => format!(
            "{:?} · {} → {}（清洗 {} 条）",
            a.format,
            a.source_path,
            a.output_path,
            a.json_transforms.len()
        ),
        StepKind::ArtifactVerify(v) => format!(
            "{} · 断言 {} 条 · MD5={}",
            v.artifact_path,
            v.json_assertions.len(),
            v.compute_md5
        ),
        StepKind::SshUpload(u) => format!("{} · {}", u.connection_id, u.local_path),
        StepKind::SshExec(s) => format!(
            "{} · target={} · {}",
            s.connection_id, s.target_key, s.remote_staged_path
        ),
        StepKind::HttpRequest(h) => format!(
            "{} {} · 断言 {} · 提取 {}",
            h.method,
            h.url,
            h.json_assertions.len(),
            h.extract_outputs.len()
        ),
        StepKind::ApprovalGate(a) => format!(
            "{} · {}",
            if a.require_in_production_only {
                "仅正式拦截"
            } else {
                "全环境拦截"
            },
            a.message
        ),
        StepKind::LocalScript(l) => {
            if let Some(ref mt) = l.mise_task
                && !mt.trim().is_empty()
            {
                format!("mise run {mt}")
            } else {
                format!(
                    "{} {}",
                    l.script_path.as_deref().unwrap_or("（连接脚本）"),
                    l.args.join(" ")
                )
            }
        }
    }
}

/// 弹窗字段输入句柄（单行 `InputState` 或多行 `EditorState`）。
#[derive(Clone)]
pub(super) enum FieldInput {
    Single(Entity<InputState>),
    Multi(Entity<EditorState>),
}

impl FieldInput {
    pub(super) fn read_string(&self, cx: &App) -> String {
        match self {
            Self::Single(i) => i.read(cx).value().to_string(),
            Self::Multi(e) => e.read(cx).value().to_string(),
        }
    }
}

/// 渲染带标签的单行或多行字段输入控件。
pub(super) fn dialog_field_any(label: impl Into<SharedString>, input: &FieldInput) -> Div {
    let body = match input {
        FieldInput::Single(i) => Input::new(i).small().into_any_element(),
        FieldInput::Multi(e) => Editor::new(e).h(px(76.)).into_any_element(),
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

/// 在弹窗表单中渲染标准带标签单行/多行输入项。
pub(super) fn dialog_field(label: impl Into<SharedString>, input: &Entity<InputState>) -> Div {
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

/// 可选空字符串清洗。
pub(super) fn non_empty_opt(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

impl WorkspacePreview {
    /// 对当前节点提取、引用或升级步骤组。先预览后提交，旧窗口不可跨工作区写入。
    pub(super) fn edit_composition(&self, job: String, w: &mut Window, cx: &mut Context<Self>) {
        let Some(ops) = &self.ops else {
            return;
        };
        let Some(p) = ops.cicd.active_pipeline() else {
            return;
        };
        let pid = p.id.clone();
        let key = ops.key;
        let cfg = ops.cicd.config_v2.clone();
        let editor = cx.new(|cx| {
            EditorState::new(w, cx)
                .soft_wrap(true)
                .default_value(r#"{"action":"capture","template":"release","steps":[]}"#)
        });
        let msg = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let inventory = cfg.library.inventory().to_string();
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let o = owner.clone();
            let editor = editor.clone();
            let input = editor.clone();
            let id = job.clone();
            let pipeline = pid.clone();
            let note = msg.clone();
            let base = cfg.clone();
            let msg_text = msg.borrow().clone();
            let mut body = v_flex()
                .w_full()
                .min_w_0()
                .gap_2()
                .child(shell::dialog_scroll_card(
                    "group-inventory",
                    px(140.),
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_x_hidden()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .whitespace_normal()
                        .child(inventory.clone()),
                    cx,
                ))
                .child(Editor::new(&editor).h(px(120.)));
            if !msg_text.is_empty() {
                body = body.child(shell::dialog_notice(
                    "circle-alert",
                    msg_text,
                    shell::Tone::Danger,
                    cx,
                ));
            }
            dialog
                .title("可复用步骤组与发布协议")
                .width(px(720.))
                .description("capture 保存新版本，steps 留空选全部。attach 追加、upgrade 升级、detach 解除关联需提供 scope。可指定 version、connection 和 target。")
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("group-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("group-preview")
                                .small()
                                .primary()
                                .label("预览变更")
                                .on_click(move |_, w, cx| {
                                    let raw = input.read(cx).value().to_string();
                                    let proposal = cicd_v2::composition::preview(
                                        &base, &pipeline, &id, &raw,
                                    )
                                    .and_then(|(draft, summary)| {
                                        gitspace_workspace::cicd::v2::settings::validate(&draft)
                                            .map_err(|e| e.to_string())?;
                                        Ok((draft, summary))
                                    });
                                    let (draft, summary) = match proposal {
                                        Ok(p) => p,
                                        Err(e) => {
                                            *note.borrow_mut() = e;
                                            w.refresh();
                                            return;
                                        }
                                    };
                                    let before = base.clone();
                                    let owner = o.clone();
                                    w.open_alert_dialog(cx, move |d, _, cx| {
                                        let o = owner.clone();
                                        let old = before.clone();
                                        let next = draft.clone();
                                        d.title("确认步骤组变更")
                                            .width(px(620.))
                                            .description("请核对即将写入配置的步骤组变更，保存后不会自动执行发布。")
                                            .child(shell::dialog_scroll_card(
                                                "group-summary",
                                                px(260.),
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .overflow_x_hidden()
                                                    .text_xs()
                                                    .font_family(cx.theme().mono_font_family.clone())
                                                    .whitespace_normal()
                                                    .child(summary.clone()),
                                                cx,
                                            ))
                                            .footer(
                                                DialogFooter::new()
                                                    .child(
                                                        Button::new("group-confirm-cancel")
                                                            .small()
                                                            .label("取消")
                                                            .on_click(|_, w, cx| w.close_dialog(cx)),
                                                    )
                                                    .child(
                                                        Button::new("group-confirm")
                                                            .small()
                                                            .primary()
                                                            .label("保存，不执行")
                                                            .on_click(move |_, w, cx| {
                                                                let _ = o.update(cx, |v, cx| {
                                                                    if let Some(ops) = &mut v.ops
                                                                        && ops.key == key
                                                                        && !ops.cicd.running
                                                                        && ops.cicd.config_v2 == old
                                                                    {
                                                                        ops.cicd.config_v2 = next.clone();
                                                                        v.persist_cicd_config_v2(
                                                                            "已保存步骤组变更",
                                                                            cx,
                                                                        );
                                                                    } else {
                                                                        v.error = Some(
                                                                            "工作区或草稿已变化，请重新预览"
                                                                                .into(),
                                                                        );
                                                                        cx.notify();
                                                                    }
                                                                });
                                                                w.close_dialog(cx);
                                                                w.close_dialog(cx);
                                                            }),
                                                    ),
                                            )
                                    });
                                }),
                        ),
                )
        });
    }

    /// 渲染「编排」视图右侧属性检查器（绝不包含日志面板）。
    pub(super) fn render_studio_inspector(
        &self,
        ops: &Ops,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &ops.cicd;
        let t = cx.theme();
        let Some(pipe) = state.active_pipeline() else {
            return v_flex().size_full().p_4().child(shell::empty(
                "layers",
                "暂无活动流水线",
                "请在顶部或下方新建一条流水线。",
                cx,
            ));
        };

        // 1. 选中 DAG 依赖边
        if state.selected_job_id.is_none()
            && let Some((ref from_id, ref to_id)) = state.selected_edge
        {
            return self.render_edge_inspector(pipe, from_id, to_id, state.running, cx);
        }

        // 2. 选中 DAG 节点
        if let Some(ref job_id) = state.selected_job_id
            && let Some(job) = pipe.jobs.iter().find(|j| &j.id == job_id)
        {
            return self.render_job_inspector(state, pipe, job, cx);
        }

        // 3. 未选中节点/边：展示流水线概览
        let _ = t;
        self.render_pipeline_inspector(state, pipe, cx)
    }

    /// 渲染选中依赖边的检查器面板。
    fn render_edge_inspector(
        &self,
        pipe: &PipelineSpec,
        from_id: &str,
        to_id: &str,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let current_trigger = pipe
            .jobs
            .iter()
            .find(|j| j.id == to_id)
            .and_then(|j| j.needs.iter().find(|d| d.job_id == from_id))
            .map(|d| d.trigger)
            .unwrap_or(DependencyTrigger::OnSuccess);
        let f_del = from_id.to_owned();
        let t_del = to_id.to_owned();
        let f_tr = from_id.to_owned();
        let t_tr = to_id.to_owned();

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(44.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border)
                    .child(
                        shell::icon("git-branch")
                            .size(px(14.))
                            .text_color(t.primary),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("依赖连线属性"),
                    )
                    .child(
                        Button::new("insp-edge-close")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("x").size(px(12.)))
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    o.cicd.selected_edge = None;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_3()
                    .child(
                        v_flex()
                            .p_3()
                            .gap_1p5()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.muted.opacity(0.18))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.muted_foreground)
                                    .child("上游节点 → 下游节点"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_family(t.mono_font_family.clone())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("{from_id}  →  {to_id}")),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("触发条件"),
                            )
                            .child({
                                let trigs = [
                                    DependencyTrigger::OnSuccess,
                                    DependencyTrigger::Always,
                                    DependencyTrigger::OnFailure,
                                ];
                                let trig_labels = [
                                    DependencyTrigger::OnSuccess.label(),
                                    DependencyTrigger::Always.label(),
                                    DependencyTrigger::OnFailure.label(),
                                ];
                                let cur_idx = trigs
                                    .iter()
                                    .position(|&x| x == current_trigger)
                                    .unwrap_or(0);
                                let owner_tr = cx.weak_entity();
                                let f_s = f_tr.clone();
                                let t_s = t_tr.clone();
                                shell::segmented_bar(
                                    "insp-edge-trig-seg",
                                    &trig_labels,
                                    cur_idx,
                                    move |ix, _, cx| {
                                        let Some(&trig) = trigs.get(ix) else { return };
                                        let f_i = f_s.clone();
                                        let t_i = t_s.clone();
                                        let _ = owner_tr.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == t_i)
                                                && let Some(dep) =
                                                    j.needs.iter_mut().find(|d| d.job_id == f_i)
                                            {
                                                dep.trigger = trig;
                                            }
                                            v.persist_cicd_config_v2("已更新依赖边触发条件", cx);
                                        });
                                    },
                                )
                                .disabled(busy)
                            }),
                    )
                    .child(
                        Button::new("insp-edge-delete")
                            .small()
                            .danger()
                            .icon(shell::icon("trash").size(px(12.)))
                            .label("删除此依赖连线")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if let Some(p) = o.cicd.active_pipeline_mut()
                                        && let Some(j) = p.jobs.iter_mut().find(|x| x.id == t_del)
                                    {
                                        j.needs.retain(|d| d.job_id != f_del);
                                    }
                                    o.cicd.selected_edge = None;
                                }
                                v.persist_cicd_config_v2("已删除 DAG 依赖连线", cx);
                            })),
                    ),
            )
    }

    /// 渲染未选中节点/边时的流水线概览检查器。
    fn render_pipeline_inspector(
        &self,
        state: &CicdState,
        pipe: &PipelineSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let waves = cicd_v2::validate_pipeline_dag(&pipe.stages, &pipe.jobs)
            .map(|a| a.waves.len())
            .unwrap_or(0);
        let stages_list = cicd_v2::ordered_stages(&pipe.stages);
        let has_stages = !stages_list.is_empty();
        let can_delete = state.config_v2.pipelines.len() > 1;
        let inputs = pipe.inputs.clone();
        let pipe_id = pipe.id.clone();
        let split_2_cnt = pipe
            .jobs
            .iter()
            .filter(|j| cicd_v2::can_split_job(j, cicd_v2::JobSplitMode::BuildUploadAndDeploy))
            .count();
        let split_3_cnt = pipe
            .jobs
            .iter()
            .filter(|j| {
                cicd_v2::can_split_job(j, cicd_v2::JobSplitMode::BuildUploadDeployThreeStage)
            })
            .count();
        let r = &state.config_v2.runner;
        let pool_summary = format!(
            "并发池：构建 {} · 上传 {} · 部署 {}",
            r.build_jobs.clamp(1, 8),
            r.upload_jobs.clamp(1, 6),
            r.deploy_jobs.clamp(1, 8)
        );

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(44.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(t.border)
                    .child(shell::icon("layers").size(px(14.)).text_color(t.primary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("流水线概览"),
                    )
                    .child(shell::badge(format!("{} 节点", pipe.jobs.len()), shell::Tone::Neutral, cx)),
            )
            .child(
                div()
                    .id("insp-pipe-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .p_3()
                            .gap_3()
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_w_0()
                                    .flex_shrink_0()
                                    .p_3()
                                    .gap_1p5()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(t.border)
                                    .bg(t.muted.opacity(0.16))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(pipe.name.clone()),
                                    )
                            .child(
                                div()
                                    .text_size(ts.caption)
                                    .font_family(t.mono_font_family.clone())
                                    .font_features(shell::tabular_figures())
                                    .text_color(t.muted_foreground)
                                    .child(format!("ID: {} · {} 波拓扑", pipe.id, waves)),
                            )
                            .child(
                                div()
                                    .text_size(ts.micro)
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .child(pool_summary),
                            )
                            .when_some(pipe.description.as_ref(), |col, d| {
                                col.child(
                                    div()
                                        .pt_1()
                                        .text_xs()
                                        .text_color(t.muted_foreground)
                                        .whitespace_normal()
                                        .child(d.clone()),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .p_3()
                            .gap_2()
                            .items_center()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("原子流水线 (Fail-Fast)"),
                                    )
                                    .child(
                                        div()
                                            .text_size(ts.caption)
                                            .text_color(t.muted_foreground)
                                            .whitespace_normal()
                                            .child("任一节点失败立即中止其余在途节点"),
                                    ),
                            )
                            .child(
                                Switch::new("insp-pipe-fail-fast")
                                    .checked(pipe.fail_fast)
                                    .disabled(busy)
                                    .on_click(cx.listener(|v, on: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                        {
                                            p.fail_fast = *on;
                                        }
                                        v.persist_cicd_config_v2("已更新流水线快速失败策略", cx);
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("阶段列与同步栅栏 ({})", stages_list.len())),
                                    )
                                    .child(
                                        Button::new("insp-pipe-add-stage")
                                            .xsmall()
                                            .outline()
                                            .icon(shell::icon("plus").size(px(11.)))
                                            .label("添加阶段")
                                            .disabled(busy)
                                            .on_click(cx.listener(|v, _, w, cx| {
                                                v.open_add_stage_dialog(w, cx);
                                            })),
                                    ),
                            )
                            .when(stages_list.is_empty(), |col| {
                                col.child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_size(ts.caption)
                                                .text_color(t.muted_foreground)
                                                .child("尚未配置阶段列（按纯 DAG 自由调度）。"),
                                        )
                                        .child(
                                            Button::new("insp-pipe-init-matrix")
                                                .xsmall()
                                                .primary()
                                                .label("一键升级为 4 列并行矩阵")
                                                .disabled(busy)
                                                .on_click(cx.listener(|v, _, _, cx| {
                                                    v.run_upgrade_to_matrix_stages(cx);
                                                })),
                                        ),
                                )
                            })
                            .children(stages_list.into_iter().enumerate().map(|(si, st)| {
                                let sid_tog = st.id.clone();
                                let bar_on = st.barrier;
                                h_flex()
                                    .w_full()
                                    .px_2()
                                    .py_1()
                                    .gap_2()
                                    .items_center()
                                    .rounded(px(6.))
                                    .bg(t.muted.opacity(0.2))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .child(st.name),
                                    )
                                    .when(si == 0, |r| {
                                        r.child(shell::badge("起点", shell::Tone::Success, cx))
                                    })
                                    .when(si > 0, |r| {
                                        r.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "insp-stage-bar-{sid_tog}"
                                                )))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |v, _, _, cx| {
                                                    if v.ops
                                                        .as_ref()
                                                        .is_some_and(|o| o.cicd.running)
                                                    {
                                                        return;
                                                    }
                                                    let mut err_msg = None;
                                                    if let Some(o) = &mut v.ops
                                                        && let Some(p) =
                                                            o.cicd.active_pipeline_mut()
                                                        && let Some(idx) = p
                                                            .stages
                                                            .iter()
                                                            .position(|x| x.id == sid_tog)
                                                    {
                                                        let next = !p.stages[idx].barrier;
                                                        let mut cand = p.stages.clone();
                                                        cand[idx].barrier = next;
                                                        if let Err(e) =
                                                            cicd_v2::validate_pipeline_dag(
                                                                &cand, &p.jobs,
                                                            )
                                                        {
                                                            err_msg = Some(format!(
                                                                "无法切换栅栏：{}",
                                                                e.message
                                                            ));
                                                        } else {
                                                            p.stages[idx].barrier = next;
                                                        }
                                                    }
                                                    if let Some(msg) = err_msg {
                                                        v.error = Some(msg);
                                                        cx.notify();
                                                    } else {
                                                        v.persist_cicd_config_v2(
                                                            "已更新阶段同步栅栏",
                                                            cx,
                                                        );
                                                    }
                                                }))
                                                .child(shell::badge(
                                                    if bar_on { "栅栏" } else { "流式" },
                                                    if bar_on {
                                                        shell::Tone::Warning
                                                    } else {
                                                        shell::Tone::Neutral
                                                    },
                                                    cx,
                                                )),
                                        )
                                    })
                            })),
                    )
                    .when(
                        has_stages && (split_2_cnt > 0 || split_3_cnt > 0),
                        |c| {
                            let split_total = split_2_cnt.max(split_3_cnt);
                            c.child(
                                v_flex()
                                    .p_3()
                                    .gap_2()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(t.primary.opacity(0.35))
                                    .bg(t.primary.opacity(0.05))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("检测到 {split_total} 个可细粒度拆分节点")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ts.caption)
                                            .text_color(t.muted_foreground)
                                            .whitespace_normal()
                                            .child("一键升级为「构建 → 上传 → 后端部署 → 其他端部署」4 列并行矩阵，自动拆解复合节点并解除默认串行锁。"),
                                    )
                                    .child(
                                        Button::new("insp-pipe-split-all")
                                            .xsmall()
                                            .primary()
                                            .icon(shell::icon("scissors").size(px(11.)))
                                            .label("一键升级为 4 列并行矩阵")
                                            .disabled(busy)
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.run_upgrade_to_matrix_stages(cx);
                                            })),
                                    ),
                            )
                        },
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Button::new("insp-pipe-new")
                                    .xsmall()
                                    .primary()
                                    .icon(shell::icon("plus").size(px(11.)))
                                    .label("新建流水线…")
                                    .disabled(busy)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.open_create_pipeline_dialog(w, cx);
                                    })),
                            )
                            .child(
                                Button::new("insp-pipe-edit")
                                    .xsmall()
                                    .outline()
                                    .label("编辑信息…")
                                    .disabled(busy)
                                    .on_click(cx.listener(|v, _, w, cx| {
                                        v.open_edit_pipeline_dialog(w, cx);
                                    })),
                            )
                            .when(can_delete, |row| {
                                let del_id = pipe_id.clone();
                                row.child(
                                    Button::new("insp-pipe-del")
                                        .xsmall()
                                        .danger()
                                        .label("删除流水线")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            if let Some(o) = &mut v.ops {
                                                o.cicd
                                                    .config_v2
                                                    .pipelines
                                                    .retain(|p| p.id != del_id);
                                                o.cicd.config_v2.active_pipeline_id = o
                                                    .cicd
                                                    .config_v2
                                                    .pipelines
                                                    .first()
                                                    .map(|p| p.id.clone());
                                                o.cicd.selected_job_id = None;
                                                o.cicd.selected_edge = None;
                                            }
                                            v.persist_cicd_config_v2("已删除当前流水线", cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .p_3()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(t.border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(format!("运行时输入参数 ({})", inputs.len())),
                                    )
                                    .child(
                                        Button::new("insp-pipe-add-input")
                                            .xsmall()
                                            .outline()
                                            .icon(shell::icon("plus").size(px(11.)))
                                            .label("添加")
                                            .disabled(busy)
                                            .on_click(cx.listener(|v, _, w, cx| {
                                                v.open_add_pipeline_input_dialog(w, cx);
                                            })),
                                    ),
                            )
                            .when(inputs.is_empty(), |col| {
                                col.child(
                                    div()
                                        .text_size(ts.caption)
                                        .text_color(t.muted_foreground)
                                        .child("暂无输入参数，可用 ${{ inputs.<key> }} 引用。"),
                                )
                            })
                            .children(inputs.into_iter().map(|inp| {
                                let rm_key = inp.key.clone();
                                h_flex()
                                    .w_full()
                                    .px_2()
                                    .py_1p5()
                                    .gap_2()
                                    .items_center()
                                    .rounded(px(6.))
                                    .bg(t.muted.opacity(0.24))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .child(inp.label),
                                            )
                                            .child(
                                                div()
                                                    .text_size(ts.micro)
                                                    .font_family(t.mono_font_family.clone())
                                                    .text_color(t.muted_foreground)
                                                    .child(format!(
                                                        "{}{}",
                                                        inp.key,
                                                        inp.default_value
                                                            .as_deref()
                                                            .map(|d| format!(" = {d}"))
                                                            .unwrap_or_default()
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "insp-pipe-rm-inp-{}",
                                            inp.key
                                        )))
                                            .xsmall()
                                            .ghost()
                                            .icon(shell::icon("trash").size(px(11.)))
                                            .disabled(busy)
                                            .on_click(cx.listener(move |v, _, _, cx| {
                                                if let Some(o) = &mut v.ops
                                                    && let Some(p) =
                                                        o.cicd.active_pipeline_mut()
                                                {
                                                    p.inputs.retain(|x| x.key != rm_key);
                                                }
                                                v.persist_cicd_config_v2("已移除输入参数", cx);
                                            })),
                                    )
                            })),
                    )
                    .child(shell::dialog_notice(
                        "info",
                        "在「矩阵」视图中可拖拽卡片跨阶段列调整执行时机，点击列头「栅栏 / 流式」切换同步策略；切换至「图谱」视图可自由拖拽节点坐标与拉线连边。",
                        shell::Tone::Neutral,
                        cx,
                    )),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command_step(
        argv: Vec<&str>,
        node_heap_override_mb: Option<usize>,
        workers_override: Option<usize>,
        background_io_override: Option<bool>,
    ) -> StepSpec {
        StepSpec {
            id: "build".into(),
            name: "构建".into(),
            enabled: true,
            phase: StepPhase::Build,
            condition: None,
            continue_on_error: false,
            timeout_secs: None,
            kind: StepKind::Command(cicd_v2::CommandStep {
                argv: argv.into_iter().map(str::to_owned).collect(),
                node_heap_override_mb,
                workers_override,
                background_io_override,
                ..Default::default()
            }),
        }
    }

    #[::core::prelude::v1::test]
    fn step_summary_line_shows_command_overrides() {
        assert_eq!(
            step_summary_line(&command_step(vec![], None, None, None)),
            "尚未填写命令 argv"
        );
        assert_eq!(
            step_summary_line(&command_step(
                vec!["pnpm", "run", "build"],
                None,
                None,
                None
            )),
            "pnpm run build"
        );
        assert_eq!(
            step_summary_line(&command_step(
                vec!["pnpm", "run", "build"],
                Some(4096),
                Some(1),
                Some(true)
            )),
            "pnpm run build · Node堆覆写=4096MB · 并发覆写=1 · 后台IO=开"
        );
        assert_eq!(
            step_summary_line(&command_step(
                vec!["vite", "build"],
                None,
                None,
                Some(false)
            )),
            "vite build · 后台IO=关"
        );
    }
}
