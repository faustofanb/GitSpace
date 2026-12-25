//! DAG「编排」视图右侧属性检查器（Inspector）：
//! 支持节点基本属性与源码绑定、步骤拖拽排序与全 10 种类型化参数编辑、
//! 与画布实时双向同步的依赖防环勾选、具名产物与流水线概览管理。
//! 本组件严禁包含任何运行日志视图（日志统一由「战情」视图承载）。

use super::*;

/// 步骤列表拖拽排序载荷。
#[derive(Clone, Debug)]
struct DraggedStep {
    job_id: String,
    step_idx: usize,
}

/// 拖拽步骤时的轻量悬浮预览视图。
struct DraggedStepPreview {
    name: String,
    kind_label: &'static str,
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
fn parse_lines(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 行式字段先检查再转换，禁止通过 filter_map 静默丢弃输入。
fn check_http_fields(get: impl Fn(usize) -> String) -> Result<(), String> {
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
fn parse_u16_csv(raw: &str) -> Vec<u16> {
    raw.split([',', '，', ' '])
        .map(str::trim)
        .filter_map(|s| s.parse::<u16>().ok())
        .collect()
}

/// 解析逗号分隔字符串列表。
fn parse_csv(raw: &str) -> Vec<String> {
    raw.split([',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 解析 `KEY=VALUE` 行列表为有序 `BTreeMap`。
fn parse_kv_lines(raw: &str) -> BTreeMap<String, String> {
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
fn format_kv_lines(map: &BTreeMap<String, String>) -> String {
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
fn parse_json_assertions(raw: &str) -> Vec<cicd_v2::JsonAssertion> {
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
fn format_json_assertions(items: &[cicd_v2::JsonAssertion]) -> String {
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
fn parse_extract_outputs(raw: &str) -> Vec<cicd_v2::HttpExtractOutput> {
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
fn format_extract_outputs(items: &[cicd_v2::HttpExtractOutput]) -> String {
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
fn parse_json_transforms(raw: &str) -> Vec<cicd_v2::ArchiveJsonTransform> {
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
fn format_json_transforms(items: &[cicd_v2::ArchiveJsonTransform]) -> String {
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
fn step_summary_line(step: &StepSpec) -> String {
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
            if c.argv.is_empty() {
                "尚未填写命令 argv".into()
            } else {
                c.argv.join(" ")
            }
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
enum FieldInput {
    Single(Entity<InputState>),
    Multi(Entity<EditorState>),
}

impl FieldInput {
    fn read_string(&self, cx: &App) -> String {
        match self {
            Self::Single(i) => i.read(cx).value().to_string(),
            Self::Multi(e) => e.read(cx).value().to_string(),
        }
    }
}

/// 渲染带标签的单行或多行字段输入控件。
fn dialog_field_any(label: impl Into<SharedString>, input: &FieldInput) -> Div {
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
fn dialog_field(label: impl Into<SharedString>, input: &Entity<InputState>) -> Div {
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
fn non_empty_opt(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

impl WorkspacePreview {
    /// 对当前节点提取、引用或升级步骤组。先预览后提交，旧窗口不可跨工作区写入。
    fn edit_composition(&self, job: String, w: &mut Window, cx: &mut Context<Self>) {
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

    /// 渲染选中 DAG 节点的 4 标签配置面板（无日志）。
    fn render_job_inspector(
        &self,
        state: &CicdState,
        pipe: &PipelineSpec,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let jid = job.id.clone();
        let jid_toggle = jid.clone();
        let jid_edit = jid.clone();
        let jid_del = jid.clone();
        let active_tab = state.inspector_tab.min(3);

        let header = v_flex()
            .flex_shrink_0()
            .border_b_1()
            .border_color(t.border)
            .child(
                h_flex()
                    .px_3()
                    .pt_2p5()
                    .pb_2()
                    .gap_2()
                    .items_center()
                    .child(
                        shell::icon(job_icon_name(job))
                            .size(px(15.))
                            .text_color(t.primary)
                            .flex_shrink_0(),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(job.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(ts.micro)
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .child(job.id.clone()),
                            ),
                    )
                    .child(
                        Switch::new("insp-job-enabled")
                            .checked(job.enabled)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, on: &bool, _, cx| {
                                let mut linked_cnt = 0usize;
                                if let Some(o) = &mut v.ops {
                                    let smart = o.cicd.smart_link_select;
                                    if let Some(p) = o.cicd.active_pipeline_mut() {
                                        linked_cnt = cicd_v2::set_job_enabled_smart(
                                            &mut p.jobs,
                                            &jid_toggle,
                                            *on,
                                            smart,
                                        )
                                        .len();
                                    }
                                }
                                let msg = if linked_cnt > 0 {
                                    format!(
                                        "已更新节点启用状态（联动调整 {linked_cnt} 个关联节点）"
                                    )
                                } else {
                                    "已更新节点启用状态".into()
                                };
                                v.persist_cicd_config_v2(&msg, cx);
                            })),
                    )
                    .child(
                        Button::new("insp-job-edit-meta")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("pencil").size(px(12.)))
                            .tooltip("编辑节点名称、分组、重试与超时")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_edit_job_meta_dialog(jid_edit.clone(), w, cx);
                            })),
                    )
                    .child(
                        Button::new("insp-job-delete")
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(12.)))
                            .tooltip("删除节点并清理相关依赖边")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if let Some(p) = o.cicd.active_pipeline_mut() {
                                        p.jobs.retain(|j| j.id != jid_del);
                                        for j in &mut p.jobs {
                                            j.needs.retain(|d| d.job_id != jid_del);
                                        }
                                    }
                                    o.cicd.selected_job_id = None;
                                }
                                v.persist_cicd_config_v2("已删除 DAG 节点", cx);
                            })),
                    ),
            )
            .child({
                let steps_lbl = format!("步骤 ({})", job.steps.len());
                let deps_lbl = format!("依赖 ({})", job.needs.len());
                let owner_tab = cx.weak_entity();
                h_flex().px_2p5().pb_2().child(shell::segmented_bar(
                    "insp-tab-seg",
                    &["基本与源码", &steps_lbl, &deps_lbl, "产物"],
                    usize::from(active_tab),
                    move |ix, _, cx| {
                        let tab_i = ix as u8;
                        let _ = owner_tab.update(cx, |v, cx| {
                            if let Some(o) = &mut v.ops
                                && o.cicd.inspector_tab != tab_i
                            {
                                o.cicd.inspector_tab = tab_i;
                                cx.notify();
                            }
                        });
                    },
                ))
            });

        let body = match active_tab {
            0 => self.render_job_tab_source(state, pipe, job, cx),
            1 => self.render_job_tab_steps(state, job, cx),
            2 => self.render_job_tab_deps(pipe, job, busy, cx),
            _ => self.render_job_tab_artifacts(job, busy, cx),
        };

        v_flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("insp-job-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .child(v_flex().w_full().min_w_0().p_3().gap_3().child(body)),
            )
    }

    /// Tab 0：基本属性、仓库绑定、源码来源（工作树/分支/挑提交）与策略覆写。
    fn render_job_tab_source(
        &self,
        state: &CicdState,
        pipe: &PipelineSpec,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let jid = job.id.clone();
        let repo_keys: Vec<String> = state.choices.keys().cloned().collect();
        let bound_label = job
            .repo_binding
            .as_ref()
            .map(|b| b.repo_rel.clone())
            .unwrap_or_else(|| "无仓任务".into());
        let owner_repo = cx.weak_entity();
        let jid_repo = jid.clone();

        let mut col = v_flex().w_full().gap_3();
        let bound_tip = bound_label.clone();
        col = col.child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .p_2p5()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("绑定仓库"),
                )
                .child(
                    Button::new("insp-repo-dd")
                        .small()
                        .outline()
                        .icon(shell::icon("folder-git-2").size(px(12.)))
                        .label(truncate_chars(&bound_label, 34))
                        .tooltip(bound_tip)
                        .disabled(busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            let o_none = owner_repo.clone();
                            let j_none = jid_repo.clone();
                            menu = menu
                                .item(PopupMenuItem::new("无仓任务（纯运维/通知/审批）").on_click(
                                    move |_, _, cx| {
                                        let _ = o_none.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == j_none)
                                            {
                                                j.repo_binding = None;
                                            }
                                            v.persist_cicd_config_v2("已解除节点仓库绑定", cx);
                                        });
                                    },
                                ))
                                .separator();
                            for rk in &repo_keys {
                                let o = owner_repo.clone();
                                let j = jid_repo.clone();
                                let r = rk.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(rk.clone())
                                        .icon(shell::menu_icon("folder-git-2"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(o) = &mut v.ops
                                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                                    && let Some(jj) =
                                                        p.jobs.iter_mut().find(|x| x.id == j)
                                                {
                                                    jj.repo_binding = Some(cicd_v2::RepoBinding {
                                                        repo_rel: r.clone(),
                                                        dev_branch: None,
                                                        remote_name: "origin".into(),
                                                        reusable_deploy_dir: None,
                                                        pull_before_build: None,
                                                        dirty_policy: None,
                                                    });
                                                }
                                                v.persist_cicd_config_v2("已更新节点绑定仓库", cx);
                                            });
                                        }),
                                );
                            }
                            menu.scrollable(true).max_h(px(360.))
                        }),
                ),
        );

        if let Some(ref rb) = job.repo_binding {
            let choices = state.choices.get(&rb.repo_rel).cloned().unwrap_or_default();
            let src_label = state
                .sources
                .get(&rb.repo_rel)
                .map(CicdSource::label)
                .unwrap_or_else(|| "默认主检出".into());
            let owner_src = cx.weak_entity();
            let rel_src = rb.repo_rel.clone();
            let rel_picker = rb.repo_rel.clone();
            let jid_pull = jid.clone();
            let jid_dirty = jid.clone();
            let jid_rb_edit = jid.clone();

            col = col.child(
                v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("本次构建源码来源"),
                    )
                    .child(
                        Button::new("insp-src-dd")
                            .small()
                            .outline()
                            .icon(shell::icon("git-branch").size(px(12.)))
                            .label(truncate_chars(&src_label, 34))
                            .tooltip(src_label.clone())
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                let o_pick = owner_src.clone();
                                let rp = rel_picker.clone();
                                menu = menu
                                    .item(
                                        PopupMenuItem::new("发布分支 / 挑提交（对比线上版本）…")
                                            .icon(shell::menu_icon("git-branch"))
                                            .on_click(move |_, w, cx| {
                                                let _ = o_pick.update(cx, |v, cx| {
                                                    v.open_release_branch_dialog_for_repo(
                                                        rp.clone(),
                                                        w,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("── 本地检出 / 工作树 ──")
                                            .disabled(true),
                                    );
                                for co in &choices.checkouts {
                                    let (o, rel, path, lbl) = (
                                        owner_src.clone(),
                                        rel_src.clone(),
                                        co.path.clone(),
                                        co.label.clone(),
                                    );
                                    menu = menu.item(
                                        PopupMenuItem::new(co.label.clone())
                                            .icon(shell::menu_icon("folder-git-2"))
                                            .on_click(move |_, _, cx| {
                                                let _ = o.update(cx, |v, cx| {
                                                    if let Some(ops) = &mut v.ops {
                                                        ops.cicd.sources.insert(
                                                            rel.clone(),
                                                            CicdSource::CurrentCheckout {
                                                                path: path.clone(),
                                                                label: lbl.clone(),
                                                            },
                                                        );
                                                        cx.notify();
                                                    }
                                                });
                                            }),
                                    );
                                }
                                if !choices.branches.is_empty() {
                                    menu = menu.separator().item(
                                        PopupMenuItem::new("── 本地分支（隔离构建）──")
                                            .disabled(true),
                                    );
                                    for br in &choices.branches {
                                        let (o, rel, bn) =
                                            (owner_src.clone(), rel_src.clone(), br.clone());
                                        menu = menu.item(
                                            PopupMenuItem::new(br.clone())
                                                .icon(shell::menu_icon("git-branch"))
                                                .on_click(move |_, _, cx| {
                                                    let _ = o.update(cx, |v, cx| {
                                                        if let Some(ops) = &mut v.ops {
                                                            ops.cicd.sources.insert(
                                                                rel.clone(),
                                                                CicdSource::LocalBranch {
                                                                    branch: bn.clone(),
                                                                },
                                                            );
                                                            cx.notify();
                                                        }
                                                    });
                                                }),
                                        );
                                    }
                                }
                                menu.scrollable(true).max_h(px(340.))
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(ts.caption)
                                    .text_color(t.muted_foreground)
                                    .child("构建前拉取远程 (ff-only)"),
                            )
                            .child({
                                let vals = [None, Some(true), Some(false)];
                                let cur_idx = vals
                                    .iter()
                                    .position(|&x| x == rb.pull_before_build)
                                    .unwrap_or(0);
                                let owner_p = cx.weak_entity();
                                let j_s = jid_pull.clone();
                                shell::segmented_bar(
                                    "insp-rb-pull-seg",
                                    &["继承全局", "开启", "关闭"],
                                    cur_idx,
                                    move |ix, _, cx| {
                                        let Some(&val) = vals.get(ix) else { return };
                                        let jj = j_s.clone();
                                        let _ = owner_p.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == jj)
                                                && let Some(ref mut r) = j.repo_binding
                                            {
                                                r.pull_before_build = val;
                                            }
                                            v.persist_cicd_config_v2("已更新节点拉取策略", cx);
                                        });
                                    },
                                )
                                .disabled(busy)
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(ts.caption)
                                    .text_color(t.muted_foreground)
                                    .child("未提交变更策略"),
                            )
                            .child({
                                let vals = [
                                    None,
                                    Some(DirtyPolicyV2::Fail),
                                    Some(DirtyPolicyV2::DiscardAndContinue),
                                    Some(DirtyPolicyV2::KeepAndBuild),
                                ];
                                let cur_idx =
                                    vals.iter().position(|&x| x == rb.dirty_policy).unwrap_or(0);
                                let owner_d = cx.weak_entity();
                                let j_s = jid_dirty.clone();
                                shell::segmented_bar(
                                    "insp-rb-dirty-seg",
                                    &["继承", "失败", "丢弃", "保留"],
                                    cur_idx,
                                    move |ix, _, cx| {
                                        let Some(&val) = vals.get(ix) else { return };
                                        let jj = j_s.clone();
                                        let _ = owner_d.update(cx, |v, cx| {
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                                && let Some(j) =
                                                    p.jobs.iter_mut().find(|x| x.id == jj)
                                                && let Some(ref mut r) = j.repo_binding
                                            {
                                                r.dirty_policy = val;
                                            }
                                            v.persist_cicd_config_v2("已更新节点脏策略", cx);
                                        });
                                    },
                                )
                                .disabled(busy)
                            }),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ts.caption)
                                    .font_family(t.mono_font_family.clone())
                                    .text_color(t.muted_foreground)
                                    .truncate()
                                    .child(format!(
                                        "远端 {} · 开发分支 {}",
                                        rb.remote_name,
                                        rb.dev_branch.as_deref().unwrap_or("自动")
                                    )),
                            )
                            .child(
                                Button::new("insp-rb-edit")
                                    .xsmall()
                                    .ghost()
                                    .label("编辑源码选项…")
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, _, w, cx| {
                                        v.open_edit_repo_binding_dialog(jid_rb_edit.clone(), w, cx);
                                    })),
                            ),
                    ),
            );
        }

        let stage_choices = cicd_v2::ordered_stages(&pipe.stages);
        let cur_stage_label = job
            .stage_id
            .as_deref()
            .and_then(|sid| {
                stage_choices
                    .iter()
                    .find(|s| s.id == sid)
                    .map(|s| s.name.clone())
            })
            .or_else(|| job.stage_id.clone())
            .unwrap_or_else(|| "未分配阶段".into());
        let owner_stage = cx.weak_entity();
        let jid_stage = jid.clone();
        let jid_meta2 = jid.clone();
        let can_split_2 = cicd_v2::can_split_job(job, cicd_v2::JobSplitMode::BuildUploadAndDeploy);
        let can_split_3 =
            cicd_v2::can_split_job(job, cicd_v2::JobSplitMode::BuildUploadDeployThreeStage);
        let shared_lock_peers = job
            .resource_group
            .as_deref()
            .filter(|g| !g.trim().is_empty())
            .map(|grp| {
                pipe.jobs
                    .iter()
                    .filter(|other| {
                        other.enabled
                            && other.id != job.id
                            && other.resource_group.as_deref() == Some(grp)
                    })
                    .count()
            })
            .unwrap_or(0);
        let jid_split2 = jid.clone();
        let jid_split3 = jid;
        col.when(!stage_choices.is_empty(), |c| {
            c.child(
                v_flex()
                    .gap_1p5()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("所属矩阵阶段列"),
                    )
                    .child(
                        Button::new("insp-stage-dd")
                            .small()
                            .outline()
                            .icon(shell::icon("columns-3").size(px(12.)))
                            .label(cur_stage_label)
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                for sc in &stage_choices {
                                    let o = owner_stage.clone();
                                    let j_id = jid_stage.clone();
                                    let s_id = sc.id.clone();
                                    let lbl = format!(
                                        "{}（{}）",
                                        sc.name,
                                        if sc.barrier { "栅栏" } else { "流式" }
                                    );
                                    menu = menu.item(PopupMenuItem::new(lbl).on_click(
                                        move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                let mut err_msg = None;
                                                if let Some(ops) = &mut v.ops
                                                    && let Some(p) = ops.cicd.active_pipeline_mut()
                                                    && let Err(e) = cicd_v2::move_job_to_stage(
                                                        &p.stages,
                                                        &mut p.jobs,
                                                        &j_id,
                                                        Some(s_id.clone()),
                                                        None,
                                                    )
                                                {
                                                    err_msg =
                                                        Some(format!("无法移动阶段列：{}", e.message));
                                                }
                                                if let Some(msg) = err_msg {
                                                    v.error = Some(msg);
                                                    cx.notify();
                                                } else {
                                                    v.persist_cicd_config_v2("已更新节点阶段列", cx);
                                                }
                                            });
                                        },
                                    ));
                                }
                                menu
                            }),
                    ),
            )
        })
        .child(
            v_flex()
                .gap_1p5()
                .p_2p5()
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
                                .child("调度与容错"),
                        )
                        .child(
                            Button::new("insp-meta-edit2")
                                .xsmall()
                                .ghost()
                                .label("编辑分组与重试…")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_edit_job_meta_dialog(jid_meta2.clone(), w, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .child(format!(
                            "组件分组: {} · 互斥组: {} · 重试: {} 次 / {}s · 超时: {}",
                            job.group_key.as_deref().unwrap_or("无"),
                            job.resource_group.as_deref().unwrap_or("无（并行）"),
                            job.retry.max_retries,
                            job.retry.backoff_secs,
                            job.timeout_secs
                                .map(|s| format!("{s}s"))
                                .unwrap_or_else(|| "默认".into())
                        )),
                )
                .when(shared_lock_peers > 0, |c| {
                    c.child(shell::dialog_notice(
                        "triangle-alert",
                        format!(
                            "另有 {shared_lock_peers} 个已启用节点共享同一互斥组，它们将严格串行执行；清空互斥组即可由三池并发调度。"
                        ),
                        shell::Tone::Warning,
                        cx,
                    ))
                })
                .when_some(job.condition.as_ref(), |c, cond| {
                    c.child(
                        div()
                            .text_size(ts.caption)
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(format!("if: {cond}")),
                    )
                }),
        )
        .when(can_split_2 || can_split_3, |c| {
            c.child(
                v_flex()
                    .gap_2()
                    .p_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(t.primary.opacity(0.32))
                    .bg(t.primary.opacity(0.05))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("节点细粒度拆分"),
                    )
                    .child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground)
                            .whitespace_normal()
                            .child("将本节点原位拆分为独立 DAG 节点并自动重写表达式与依赖边，不改动其余节点。"),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .when(can_split_2, |r| {
                                r.child(
                                    Button::new("insp-job-split2")
                                        .xsmall()
                                        .primary()
                                        .icon(shell::icon("scissors").size(px(11.)))
                                        .label("拆为 2 段（构建上传 + 部署）")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let mut res = Ok(Vec::new());
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                res = cicd_v2::split_job_in_pipeline(
                                                    &mut p.jobs,
                                                    &jid_split2,
                                                    cicd_v2::JobSplitMode::BuildUploadAndDeploy,
                                                );
                                                if let Ok(ref ids) = res {
                                                    o.cicd.selected_job_id = ids.first().cloned();
                                                }
                                            }
                                            match res {
                                                Ok(ids) => v.persist_cicd_config_v2(
                                                    &format!("已拆分为：{}", ids.join(" → ")),
                                                    cx,
                                                ),
                                                Err(e) => {
                                                    v.error = Some(e.message);
                                                    cx.notify();
                                                }
                                            }
                                        })),
                                )
                            })
                            .when(can_split_3, |r| {
                                r.child(
                                    Button::new("insp-job-split3")
                                        .xsmall()
                                        .outline()
                                        .icon(shell::icon("scissors").size(px(11.)))
                                        .label("拆为 3 段（构建 → 上传 → 部署）")
                                        .disabled(busy)
                                        .on_click(cx.listener(move |v, _, _, cx| {
                                            let mut res = Ok(Vec::new());
                                            if let Some(o) = &mut v.ops
                                                && let Some(p) = o.cicd.active_pipeline_mut()
                                            {
                                                res = cicd_v2::split_job_in_pipeline(
                                                    &mut p.jobs,
                                                    &jid_split3,
                                                    cicd_v2::JobSplitMode::BuildUploadDeployThreeStage,
                                                );
                                                if let Ok(ref ids) = res {
                                                    o.cicd.selected_job_id = ids.first().cloned();
                                                }
                                            }
                                            match res {
                                                Ok(ids) => v.persist_cicd_config_v2(
                                                    &format!("已拆分为：{}", ids.join(" → ")),
                                                    cx,
                                                ),
                                                Err(e) => {
                                                    v.error = Some(e.message);
                                                    cx.notify();
                                                }
                                            }
                                        })),
                                )
                            }),
                    ),
            )
        })
    }

    /// Tab 1：有序步骤列表（支持拖拽重排、上下微调、启停开关、VersionBump 显式推送警示与参数弹窗）。
    fn render_job_tab_steps(
        &self,
        state: &CicdState,
        job: &JobSpec,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let busy = state.running;
        let allow_push = state.config_v2.runner.allow_ci_git_push;
        let jid = job.id.clone();
        let owner_add = cx.weak_entity();
        let jid_add = jid.clone();
        let group_job = jid.clone();
        let total = job.steps.len();

        let mut col = v_flex().w_full().gap_2();
        col = col.child(
            h_flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .text_size(ts.caption)
                        .text_color(t.muted_foreground)
                        .child("拖拽卡片或使用 ↑/↓ 调整步骤顺序"),
                )
                .child(
                    Button::new("insp-compose")
                        .xsmall()
                        .outline()
                        .label("步骤组")
                        .disabled(busy)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.edit_composition(group_job.clone(), w, cx)
                        })),
                )
                .child(
                    Button::new("insp-add-step")
                        .xsmall()
                        .primary()
                        .icon(shell::icon("plus").size(px(11.)))
                        .label("添加步骤")
                        .disabled(busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.label("选择步骤类型");
                            for (key, lbl, maker) in ALL_STEP_KINDS {
                                let o = owner_add.clone();
                                let jj = jid_add.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(lbl)
                                        .icon(shell::menu_icon("plus"))
                                        .on_click(move |_, _, cx| {
                                            let _ = o.update(cx, |v, cx| {
                                                if let Some(ops) = &mut v.ops
                                                    && let Some(p) = ops.cicd.active_pipeline_mut()
                                                    && let Some(j) =
                                                        p.jobs.iter_mut().find(|x| x.id == jj)
                                                {
                                                    let sid = next_unique_step_id(j, key);
                                                    let kind = maker();
                                                    let is_bump =
                                                        matches!(kind, StepKind::VersionBump(_));
                                                    j.steps.push(StepSpec {
                                                        id: sid.clone(),
                                                        name: kind.label().into(),
                                                        enabled: !is_bump,
                                                        phase: StepPhase::Auto,
                                                        condition: None,
                                                        continue_on_error: false,
                                                        timeout_secs: None,
                                                        kind,
                                                    });
                                                    ops.cicd.expanded_step_id = Some(sid);
                                                }
                                                v.persist_cicd_config_v2("已添加节点步骤", cx);
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                ),
        );

        if job.steps.is_empty() {
            col = col.child(shell::empty(
                "list-checks",
                "暂无步骤",
                "点击右上角「添加步骤」构建该节点的执行链。",
                cx,
            ));
            return col;
        }

        for (sidx, step) in job.steps.iter().enumerate() {
            let sid = step.id.clone();
            let expanded = state.expanded_step_id.as_deref() == Some(sid.as_str());
            let j_en = jid.clone();
            let s_en = sid.clone();
            let j_exp = jid.clone();
            let s_exp = sid.clone();
            let j_edit = jid.clone();
            let s_edit = sid.clone();
            let j_del = jid.clone();
            let s_del = sid.clone();
            let j_up = jid.clone();
            let j_dn = jid.clone();
            let j_drop = jid.clone();
            let drag_payload = DraggedStep {
                job_id: jid.clone(),
                step_idx: sidx,
            };
            let drag_name = step.name.clone();
            let drag_kind = step.kind.label();
            let summary = step_summary_line(step);
            let is_bump = match &step.kind {
                StepKind::VersionBump(v) => Some(v.clone()),
                _ => None,
            };
            let _ = j_exp;

            let mut card = v_flex()
                .id(SharedString::from(format!("insp-step-card-{jid}-{sid}")))
                .w_full()
                .p_2()
                .gap_1p5()
                .rounded(px(8.))
                .border_1()
                .border_color(if expanded {
                    t.primary.opacity(0.45)
                } else {
                    t.border
                })
                .bg(if step.enabled {
                    t.background
                } else {
                    t.muted.opacity(0.32)
                })
                .when(!busy, |el| {
                    el.on_drag(drag_payload, move |_, _, _, cx| {
                        let nm = drag_name.clone();
                        cx.new(|_| DraggedStepPreview {
                            name: nm,
                            kind_label: drag_kind,
                        })
                    })
                    .drag_over::<DraggedStep>(|style, _, _, cx| {
                        style
                            .border_t_2()
                            .border_color(cx.theme().primary)
                            .bg(cx.theme().primary.opacity(0.05))
                    })
                    .on_drop(cx.listener(
                        move |v, drag: &DraggedStep, _, cx| {
                            if drag.job_id == j_drop && drag.step_idx != sidx {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_drop)
                                    && drag.step_idx < j.steps.len()
                                    && sidx < j.steps.len()
                                {
                                    let item = j.steps.remove(drag.step_idx);
                                    j.steps.insert(sidx, item);
                                }
                                v.persist_cicd_config_v2("已调整步骤顺序", cx);
                            }
                        },
                    ))
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_size(ts.micro)
                                .font_family(t.mono_font_family.clone())
                                .font_features(shell::tabular_figures())
                                .text_color(t.muted_foreground)
                                .child(format!("#{}", sidx + 1)),
                        )
                        .child(shell::badge(step.kind.label(), shell::Tone::Neutral, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(step.name.clone()),
                        )
                        .child(
                            Switch::new(SharedString::from(format!("insp-step-en-{jid}-{sid}")))
                                .checked(step.enabled)
                                .disabled(busy)
                                .on_click(cx.listener(move |v, on: &bool, _, cx| {
                                    if let Some(o) = &mut v.ops
                                        && let Some(p) = o.cicd.active_pipeline_mut()
                                        && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_en)
                                        && let Some(s) = j.steps.iter_mut().find(|x| x.id == s_en)
                                    {
                                        s.enabled = *on;
                                    }
                                    v.persist_cicd_config_v2("已更新步骤启用状态", cx);
                                })),
                        ),
                );

            if let Some(ref vb) = is_bump {
                let j_push = jid.clone();
                let s_push = sid.clone();
                card = card.child(
                    v_flex()
                        .gap_1()
                        .p_2()
                        .rounded(px(6.))
                        .bg(t.warning.opacity(0.08))
                        .border_1()
                        .border_color(t.warning.opacity(0.32))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(shell::badge(
                                    if step.enabled {
                                        "已开启升位"
                                    } else {
                                        "显式可选 · 默认关闭"
                                    },
                                    if step.enabled {
                                        shell::Tone::Primary
                                    } else {
                                        shell::Tone::Warning
                                    },
                                    cx,
                                ))
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "insp-bump-push-{jid}-{sid}"
                                    )))
                                    .label("自动 commit & push")
                                    .checked(vb.auto_commit_push)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |v, val: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) =
                                                p.jobs.iter_mut().find(|x| x.id == j_push)
                                            && let Some(s) =
                                                j.steps.iter_mut().find(|x| x.id == s_push)
                                            && let StepKind::VersionBump(ref mut inner) = s.kind
                                        {
                                            inner.auto_commit_push = *val;
                                        }
                                        v.persist_cicd_config_v2("已更新版本升位推送开关", cx);
                                    })),
                                ),
                        )
                        .when(!allow_push && vb.auto_commit_push, |wbox| {
                            wbox.child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(ts.caption)
                                            .text_color(t.warning)
                                            .whitespace_normal()
                                            .child("全局推送保护未开启，运行时将拦截自动推送。"),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "insp-bump-runner-{jid}-{sid}"
                                        )))
                                        .xsmall()
                                        .outline()
                                        .label("去开启")
                                        .on_click(
                                            cx.listener(|v, _, w, cx| {
                                                v.open_ops_cicd_config(
                                                    CicdConfigSection::Runner,
                                                    w,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            )
                        }),
                );
            }

            card = card.child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("insp-step-exp-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(
                                shell::icon(if expanded {
                                    "chevron-down"
                                } else {
                                    "chevron-right"
                                })
                                .size(px(11.)),
                            )
                            .label(if expanded { "收起" } else { "详情" })
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops {
                                    if o.cicd.expanded_step_id.as_deref() == Some(s_exp.as_str()) {
                                        o.cicd.expanded_step_id = None;
                                    } else {
                                        o.cicd.expanded_step_id = Some(s_exp.clone());
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-edit-{jid}-{sid}")))
                            .xsmall()
                            .outline()
                            .label("编辑参数…")
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, w, cx| {
                                v.open_edit_step_dialog(j_edit.clone(), s_edit.clone(), w, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(SharedString::from(format!("insp-step-up-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("arrow-up").size(px(11.)))
                            .disabled(busy || sidx == 0)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_up)
                                    && sidx > 0
                                    && sidx < j.steps.len()
                                {
                                    j.steps.swap(sidx - 1, sidx);
                                }
                                v.persist_cicd_config_v2("已上移步骤", cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-dn-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("arrow-down").size(px(11.)))
                            .disabled(busy || sidx + 1 >= total)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_dn)
                                    && sidx + 1 < j.steps.len()
                                {
                                    j.steps.swap(sidx, sidx + 1);
                                }
                                v.persist_cicd_config_v2("已下移步骤", cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("insp-step-del-{jid}-{sid}")))
                            .xsmall()
                            .ghost()
                            .icon(shell::icon("trash").size(px(11.)))
                            .disabled(busy)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if let Some(o) = &mut v.ops
                                    && let Some(p) = o.cicd.active_pipeline_mut()
                                    && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_del)
                                {
                                    j.steps.retain(|s| s.id != s_del);
                                }
                                v.persist_cicd_config_v2("已删除步骤", cx);
                            })),
                    ),
            );

            if expanded {
                card = card.child(
                    v_flex()
                        .w_full()
                        .p_2()
                        .gap_1()
                        .rounded(px(6.))
                        .bg(t.muted.opacity(0.24))
                        .child(
                            div()
                                .text_size(ts.micro)
                                .font_family(t.mono_font_family.clone())
                                .text_color(t.muted_foreground)
                                .child(format!(
                                    "id={} · 阶段={}{}",
                                    step.id,
                                    step.phase.label(),
                                    if step.continue_on_error {
                                        " · 失败继续"
                                    } else {
                                        ""
                                    }
                                )),
                        )
                        .child(
                            div()
                                .text_size(ts.caption)
                                .font_family(t.mono_font_family.clone())
                                .whitespace_normal()
                                .child(summary),
                        ),
                );
            }
            col = col.child(card);
        }
        col
    }

    /// Tab 2：与画布拉线双向同步的 DAG 前置依赖勾选列表（实时防环禁用）。
    fn render_job_tab_deps(
        &self,
        pipe: &PipelineSpec,
        job: &JobSpec,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let jid = job.id.clone();
        let mut col = v_flex().w_full().gap_2();
        col = col.child(shell::dialog_notice(
            "info",
            "勾选前置依赖与画布拉线实时双向同步；会形成循环依赖的节点已自动禁用。",
            shell::Tone::Neutral,
            cx,
        ));
        let others: Vec<&JobSpec> = pipe.jobs.iter().filter(|c| c.id != job.id).collect();
        if others.is_empty() {
            return col.child(shell::empty(
                "git-merge",
                "暂无其他节点",
                "请先在画布添加其他节点后再设置依赖关系。",
                cx,
            ));
        }
        for cand in others.into_iter() {
            let existing = job.needs.iter().find(|d| d.job_id == cand.id);
            let checked = existing.is_some();
            let cur_trig = existing
                .map(|d| d.trigger)
                .unwrap_or(DependencyTrigger::OnSuccess);
            let creates_cycle = !checked
                && cicd_v2::would_create_cycle_with_stages(
                    &pipe.stages,
                    &pipe.jobs,
                    &cand.id,
                    &job.id,
                );
            let j_chk = jid.clone();
            let c_chk = cand.id.clone();
            let j_tr = jid.clone();
            let c_tr = cand.id.clone();
            col = col.child(
                v_flex()
                    .w_full()
                    .p_2()
                    .gap_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if checked {
                        t.primary.opacity(0.42)
                    } else {
                        t.border
                    })
                    .bg(if creates_cycle {
                        t.muted.opacity(0.28)
                    } else {
                        t.background
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Checkbox::new(SharedString::from(format!(
                                    "insp-dep-chk-{jid}-{}",
                                    cand.id
                                )))
                                .checked(checked)
                                .disabled(busy || creates_cycle)
                                .label(cand.name.clone())
                                .on_click(cx.listener(
                                    move |v, val: &bool, _, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) =
                                                p.jobs.iter_mut().find(|x| x.id == j_chk)
                                        {
                                            if *val {
                                                if !j.needs.iter().any(|d| d.job_id == c_chk) {
                                                    j.needs.push(JobDependency {
                                                        job_id: c_chk.clone(),
                                                        trigger: DependencyTrigger::OnSuccess,
                                                    });
                                                }
                                            } else {
                                                j.needs.retain(|d| d.job_id != c_chk);
                                            }
                                        }
                                        v.persist_cicd_config_v2("已更新节点依赖关系", cx);
                                    },
                                )),
                            )
                            .child(div().flex_1())
                            .when(creates_cycle, |r| {
                                r.child(shell::badge("会成环", shell::Tone::Danger, cx))
                            })
                            .when(!creates_cycle, |r| {
                                r.child(
                                    div()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .text_color(t.muted_foreground)
                                        .child(cand.id.clone()),
                                )
                            }),
                    )
                    .when(checked, |c| {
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
                        let trig_idx = trigs.iter().position(|&x| x == cur_trig).unwrap_or(0);
                        let owner_tr = cx.weak_entity();
                        let jt = j_tr.clone();
                        let ct = c_tr.clone();
                        let seg_id = SharedString::from(format!("insp-dep-tr-{jid}-{}", cand.id));
                        c.child(
                            shell::segmented_bar(
                                seg_id,
                                &trig_labels,
                                trig_idx,
                                move |ix, _, cx| {
                                    let Some(&trig) = trigs.get(ix) else { return };
                                    let j_i = jt.clone();
                                    let c_i = ct.clone();
                                    let _ = owner_tr.update(cx, |v, cx| {
                                        if let Some(o) = &mut v.ops
                                            && let Some(p) = o.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_i)
                                            && let Some(d) =
                                                j.needs.iter_mut().find(|x| x.job_id == c_i)
                                        {
                                            d.trigger = trig;
                                        }
                                        v.persist_cicd_config_v2("已更新依赖触发条件", cx);
                                    });
                                },
                            )
                            .disabled(busy),
                        )
                    }),
            );
        }
        col
    }

    /// Tab 3：具名产物导出声明与表达式变量参考。
    fn render_job_tab_artifacts(&self, job: &JobSpec, busy: bool, cx: &mut Context<Self>) -> Div {
        let t = cx.theme();
        let ts = crate::themes::type_scale(cx);
        let jid = job.id.clone();
        let jid_add = jid.clone();
        let mut col = v_flex().w_full().gap_3();
        col = col.child(
            v_flex()
                .p_2p5()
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
                                .child(format!("具名产物声明 ({})", job.artifacts.len())),
                        )
                        .child(
                            Button::new("insp-add-artifact")
                                .xsmall()
                                .primary()
                                .icon(shell::icon("plus").size(px(11.)))
                                .label("添加")
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, w, cx| {
                                    v.open_add_artifact_dialog(jid_add.clone(), w, cx);
                                })),
                        ),
                )
                .when(job.artifacts.is_empty(), |c| {
                    c.child(
                        div()
                            .text_size(ts.caption)
                            .text_color(t.muted_foreground)
                            .child("暂无显式声明（ArchivePack / ArtifactVerify 步骤仍会自动导出产物）。"),
                    )
                })
                .children(job.artifacts.iter().map(|art| {
                    let j_rm = jid.clone();
                    let rm_name = art.name.clone();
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
                                        .child(art.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(ts.micro)
                                        .font_family(t.mono_font_family.clone())
                                        .text_color(t.muted_foreground)
                                        .truncate()
                                        .child(art.path.clone()),
                                ),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "insp-rm-art-{jid}-{}",
                                art.name
                            )))
                                .xsmall()
                                .ghost()
                                .icon(shell::icon("trash").size(px(11.)))
                                .disabled(busy)
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    if let Some(o) = &mut v.ops
                                        && let Some(p) = o.cicd.active_pipeline_mut()
                                        && let Some(j) = p.jobs.iter_mut().find(|x| x.id == j_rm)
                                    {
                                        j.artifacts.retain(|a| a.name != rm_name);
                                    }
                                    v.persist_cicd_config_v2("已移除产物声明", cx);
                                })),
                        )
                })),
        );
        col.child(
            v_flex()
                .p_2p5()
                .gap_1()
                .rounded(px(8.))
                .border_1()
                .border_color(t.border)
                .bg(t.muted.opacity(0.14))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("可用表达式变量"),
                )
                .children(
                    [
                        "${{ env.vars.<KEY> }}",
                        "${{ secrets.<KEY> }}",
                        "${{ connections.<id>.<field> }}",
                        "${{ steps.<id>.outputs.<key> }}",
                        "${{ jobs.<id>.artifacts.<name>.path }}",
                        "${{ version.name }} / ${{ version.code }}",
                    ]
                    .into_iter()
                    .map(|expr| {
                        div()
                            .text_size(ts.micro)
                            .font_family(t.mono_font_family.clone())
                            .text_color(t.muted_foreground)
                            .child(expr)
                    }),
                ),
        )
    }

    /// 弹窗：新建流水线。
    pub(in crate::preview::ops::cicd) fn open_create_pipeline_dialog(
        &self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 release-mobile"));
        let name_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 移动端热更新流水线"));
        let desc_in = cx.new(|cx| InputState::new(w, cx).placeholder("可选用途说明"));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (i_i, n_i, d_i) = (id_in.clone(), name_in.clone(), desc_in.clone());
            let o = owner.clone();
            dialog
                .title("新建流水线")
                .description("创建一条全新的独立 DAG 流水线，创建后可从画布左上角添加节点。")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("流水线 ID", &id_in))
                        .child(dialog_field("显示名称", &name_in))
                        .child(dialog_field("说明（可选）", &desc_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("new-pipe-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("new-pipe-ok")
                                .small()
                                .primary()
                                .label("创建")
                                .on_click(move |_, w, cx| {
                                    let raw_id = i_i.read(cx).value().trim().to_owned();
                                    let name = n_i.read(cx).value().trim().to_owned();
                                    let desc = non_empty_opt(&d_i.read(cx).value());
                                    if raw_id.is_empty() || name.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            let base: String = raw_id
                                                .chars()
                                                .map(|c| {
                                                    if c.is_ascii_alphanumeric()
                                                        || matches!(c, '-' | '_')
                                                    {
                                                        c.to_ascii_lowercase()
                                                    } else {
                                                        '-'
                                                    }
                                                })
                                                .collect();
                                            let mut id = base.trim_matches('-').to_owned();
                                            if id.is_empty() {
                                                id = "pipeline".into();
                                            }
                                            if ops
                                                .cicd
                                                .config_v2
                                                .pipelines
                                                .iter()
                                                .any(|p| p.id == id)
                                            {
                                                let orig = id.clone();
                                                for n in 2..999 {
                                                    let cand = format!("{orig}-{n}");
                                                    if !ops
                                                        .cicd
                                                        .config_v2
                                                        .pipelines
                                                        .iter()
                                                        .any(|p| p.id == cand)
                                                    {
                                                        id = cand;
                                                        break;
                                                    }
                                                }
                                            }
                                            ops.cicd.config_v2.pipelines.push(PipelineSpec {
                                                id: id.clone(),
                                                name,
                                                description: desc,
                                                fail_fast: ops.cicd.config_v2.runner.fail_fast,
                                                inputs: Vec::new(),
                                                lanes: Vec::new(),
                                                stages: cicd_v2::default_matrix_stages(),
                                                jobs: Vec::new(),
                                            });
                                            ops.cicd.config_v2.active_pipeline_id = Some(id);
                                            ops.cicd.selected_job_id = None;
                                            ops.cicd.selected_edge = None;
                                            ops.cicd.studio_pan = (0.0, 0.0);
                                        }
                                        v.persist_cicd_config_v2("已新建流水线", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：编辑当前流水线名称与描述。
    fn open_edit_pipeline_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(pipe) = self.ops.as_ref().and_then(|o| o.cicd.active_pipeline()) else {
            return;
        };
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(pipe.name.clone()));
        let desc_in = cx.new(|cx| {
            InputState::new(w, cx).default_value(pipe.description.clone().unwrap_or_default())
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (n_i, d_i) = (name_in.clone(), desc_in.clone());
            let o = owner.clone();
            dialog
                .title("编辑流水线信息")
                .width(px(500.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("流水线名称", &name_in))
                        .child(dialog_field("描述（可选）", &desc_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ep-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ep-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let name = n_i.read(cx).value().trim().to_owned();
                                    let desc = non_empty_opt(&d_i.read(cx).value());
                                    if name.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                        {
                                            p.name = name;
                                            p.description = desc;
                                        }
                                        v.persist_cicd_config_v2("已更新流水线信息", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：新增流水线运行时输入参数。
    fn open_add_pipeline_input_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
        let key_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 release_note"));
        let lbl_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 发布说明"));
        let def_in = cx.new(|cx| InputState::new(w, cx).placeholder("默认值（可选）"));
        let req_cell = std::rc::Rc::new(std::cell::Cell::new(false));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (k_i, l_i, d_i) = (key_in.clone(), lbl_in.clone(), def_in.clone());
            let (rc_sw, rc_ok) = (req_cell.clone(), req_cell.clone());
            let o = owner.clone();
            let o_chk = owner.clone();
            dialog
                .title("添加输入参数")
                .width(px(480.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("参数键名", &key_in))
                        .child(dialog_field("显示标签", &lbl_in))
                        .child(dialog_field("默认值（可选）", &def_in))
                        .child(
                            Checkbox::new("inp-add-req")
                                .label("必填参数")
                                .checked(req_cell.get())
                                .on_click(move |on: &bool, w, cx| {
                                    rc_sw.set(*on);
                                    let _ = o_chk.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("ainp-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("ainp-ok")
                                .small()
                                .primary()
                                .label("添加")
                                .on_click(move |_, w, cx| {
                                    let key = k_i.read(cx).value().trim().to_owned();
                                    let label = l_i.read(cx).value().trim().to_owned();
                                    let default_value = non_empty_opt(&d_i.read(cx).value());
                                    if key.is_empty() || label.is_empty() {
                                        return;
                                    }
                                    let required = rc_ok.get();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                        {
                                            p.inputs.retain(|x| x.key != key);
                                            p.inputs.push(cicd_v2::PipelineInputSpec {
                                                key,
                                                label,
                                                default_value,
                                                required,
                                            });
                                        }
                                        v.persist_cicd_config_v2("已添加流水线输入参数", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：编辑 DAG 节点基本属性与调度/重试策略。
    fn open_edit_job_meta_dialog(&self, job_id: String, w: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.active_pipeline())
            .and_then(|p| p.jobs.iter().find(|j| j.id == job_id))
            .cloned()
        else {
            return;
        };
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(job.name.clone()));
        let gk_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(job.group_key.clone().unwrap_or_default())
                .placeholder("如 backend / web（用于同组件联动与提取回填）")
        });
        let rg_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(job.resource_group.clone().unwrap_or_default())
                .placeholder("留空默认并行；填入同名锁则强制串行")
        });
        let lane_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(job.lane_id.clone().unwrap_or_default())
                .placeholder("可选视觉泳道 ID")
        });
        let timeout_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(job.timeout_secs.map(|x| x.to_string()).unwrap_or_default())
                .placeholder("超时秒数（留空无限制）")
        });
        let retries_in =
            cx.new(|cx| InputState::new(w, cx).default_value(job.retry.max_retries.to_string()));
        let backoff_in =
            cx.new(|cx| InputState::new(w, cx).default_value(job.retry.backoff_secs.to_string()));
        let cond_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(job.condition.clone().unwrap_or_default())
                .placeholder("可选执行条件表达式")
        });
        let coe_cell = std::rc::Rc::new(std::cell::Cell::new(job.continue_on_error));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (ni, gki, rgi, li, ti, ri, bi, ci) = (
                name_in.clone(),
                gk_in.clone(),
                rg_in.clone(),
                lane_in.clone(),
                timeout_in.clone(),
                retries_in.clone(),
                backoff_in.clone(),
                cond_in.clone(),
            );
            let (c_sw, c_ok) = (coe_cell.clone(), coe_cell.clone());
            let o = owner.clone();
            let o_chk = owner.clone();
            let jid = job_id.clone();
            dialog
                .title(format!("编辑节点属性 · {}", job.id))
                .width(px(560.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(dialog_field("节点名称", &name_in))
                        .child(dialog_field("逻辑组件分组 (group_key，可选)", &gk_in))
                        .child(dialog_field("并发互斥组 (resource_group)", &rg_in))
                        .child(dialog_field("视觉泳道 ID（可选）", &lane_in))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(dialog_field("超时秒数", &timeout_in))
                                .child(dialog_field("重试次数", &retries_in))
                                .child(dialog_field("重试退避(s)", &backoff_in)),
                        )
                        .child(dialog_field("执行条件表达式（可选）", &cond_in))
                        .child(
                            Checkbox::new("job-meta-coe")
                                .label("节点失败时允许继续（不阻断流水线）")
                                .checked(coe_cell.get())
                                .on_click(move |on: &bool, w, cx| {
                                    c_sw.set(*on);
                                    let _ = o_chk.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("jm-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("jm-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let name = ni.read(cx).value().trim().to_owned();
                                    if name.is_empty() {
                                        return;
                                    }
                                    let group_key = non_empty_opt(&gki.read(cx).value());
                                    let resource_group = non_empty_opt(&rgi.read(cx).value());
                                    let lane_id = non_empty_opt(&li.read(cx).value());
                                    let timeout_secs = ti.read(cx).value().trim().parse().ok();
                                    let max_retries =
                                        ri.read(cx).value().trim().parse().unwrap_or(0);
                                    let backoff_secs =
                                        bi.read(cx).value().trim().parse().unwrap_or(0);
                                    let condition = non_empty_opt(&ci.read(cx).value());
                                    let continue_on_error = c_ok.get();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == jid)
                                        {
                                            j.name = name;
                                            j.group_key = group_key;
                                            j.resource_group = resource_group;
                                            j.lane_id = lane_id;
                                            j.timeout_secs = timeout_secs;
                                            j.retry = cicd_v2::RetryPolicy {
                                                max_retries,
                                                backoff_secs,
                                            };
                                            j.condition = condition;
                                            j.continue_on_error = continue_on_error;
                                        }
                                        v.persist_cicd_config_v2("已保存节点属性", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：编辑仓库绑定高级选项（默认开发分支 / 远端名 / 独立部署目录）。
    fn open_edit_repo_binding_dialog(
        &self,
        job_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rb) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.active_pipeline())
            .and_then(|p| p.jobs.iter().find(|j| j.id == job_id))
            .and_then(|j| j.repo_binding.clone())
        else {
            return;
        };
        let remote_in = cx.new(|cx| InputState::new(w, cx).default_value(rb.remote_name.clone()));
        let dev_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(rb.dev_branch.clone().unwrap_or_default())
                .placeholder("留空自动使用主检出当前分支")
        });
        let dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(rb.reusable_deploy_dir.clone().unwrap_or_default())
                .placeholder("可选独立部署克隆目录绝对路径")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (ri, di, dri) = (remote_in.clone(), dev_in.clone(), dir_in.clone());
            let o = owner.clone();
            let jid = job_id.clone();
            dialog
                .title("编辑源码绑定选项")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("Git 远端名称", &remote_in))
                        .child(dialog_field("默认开发分支短名", &dev_in))
                        .child(dialog_field("独立未纳管部署目录（可选）", &dir_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("rb-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("rb-save")
                                .small()
                                .primary()
                                .label("保存")
                                .on_click(move |_, w, cx| {
                                    let remote_name = ri.read(cx).value().trim().to_owned();
                                    let dev_branch = non_empty_opt(&di.read(cx).value());
                                    let reusable_deploy_dir = non_empty_opt(&dri.read(cx).value());
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == jid)
                                            && let Some(ref mut r) = j.repo_binding
                                        {
                                            if !remote_name.is_empty() {
                                                r.remote_name = remote_name;
                                            }
                                            r.dev_branch = dev_branch;
                                            r.reusable_deploy_dir = reusable_deploy_dir;
                                        }
                                        v.persist_cicd_config_v2("已更新源码绑定选项", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：添加节点具名产物声明。
    fn open_add_artifact_dialog(&self, job_id: String, w: &mut Window, cx: &mut Context<Self>) {
        let name_in = cx.new(|cx| InputState::new(w, cx).placeholder("例如 dist / wgt / jar"));
        let path_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}.zip")
        });
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, _| {
            let (ni, pi) = (name_in.clone(), path_in.clone());
            let o = owner.clone();
            let jid = job_id.clone();
            dialog
                .title("添加具名产物声明")
                .width(px(520.))
                .child(
                    v_flex()
                        .gap_2p5()
                        .child(dialog_field("产物名称", &name_in))
                        .child(dialog_field("产物路径模板", &path_in)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("art-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("art-ok")
                                .small()
                                .primary()
                                .label("添加")
                                .on_click(move |_, w, cx| {
                                    let name = ni.read(cx).value().trim().to_owned();
                                    let path = pi.read(cx).value().trim().to_owned();
                                    if name.is_empty() || path.is_empty() {
                                        return;
                                    }
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == jid)
                                        {
                                            j.artifacts.retain(|a| a.name != name);
                                            j.artifacts
                                                .push(cicd_v2::ArtifactExportSpec { name, path });
                                        }
                                        v.persist_cicd_config_v2("已添加产物声明", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 弹窗：按具体 `StepKind` 类型编辑步骤全部参数（支持全部 10 种类型）。
    fn open_edit_step_dialog(
        &self,
        job_id: String,
        step_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(step) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.active_pipeline())
            .and_then(|p| p.jobs.iter().find(|j| j.id == job_id))
            .and_then(|j| j.steps.iter().find(|s| s.id == step_id))
            .cloned()
        else {
            return;
        };

        let impact = self
            .ops
            .as_ref()
            .map(|o| {
                o.cicd
                    .config_v2
                    .environments
                    .iter()
                    .map(|env| {
                        gitspace_workspace::cicd::v2::settings::step_preview(&step.kind, env)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let id_in = cx.new(|cx| InputState::new(w, cx).default_value(step.id.clone()));
        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(step.name.clone()));
        let cond_in = cx.new(|cx| {
            InputState::new(w, cx).default_value(step.condition.clone().unwrap_or_default())
        });
        let timeout_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(step.timeout_secs.map(|x| x.to_string()).unwrap_or_default())
                .placeholder("超时秒数（可选）")
        });
        let phase_cell = std::rc::Rc::new(std::cell::Cell::new(step.phase));
        let coe_cell = std::rc::Rc::new(std::cell::Cell::new(step.continue_on_error));

        // 统一准备通用与变体专用输入框（仅分配实际对应变体字段）。
        let mut f_vec: Vec<(&'static str, FieldInput)> = Vec::new();
        let mut c_vec: Vec<(&'static str, std::rc::Rc<std::cell::Cell<bool>>)> = Vec::new();
        let mk_in = |w: &mut Window, cx: &mut Context<Self>, val: String, ph: &'static str| {
            FieldInput::Single(
                cx.new(|cx| InputState::new(w, cx).default_value(val).placeholder(ph)),
            )
        };
        let mk_ml = |w: &mut Window, cx: &mut Context<Self>, val: String, _ph: &'static str| {
            FieldInput::Multi(
                cx.new(|cx| EditorState::new(w, cx).soft_wrap(true).default_value(val)),
            )
        };

        let kind_tag = match &step.kind {
            StepKind::GitCheckout(g) => {
                f_vec.push((
                    "拉取覆盖（true / false / 留空继承）",
                    mk_in(
                        w,
                        cx,
                        g.pull_before_build
                            .map(|b| b.to_string())
                            .unwrap_or_default(),
                        "留空继承节点/全局设置",
                    ),
                ));
                f_vec.push((
                    "脏策略覆盖（fail / discard_and_continue / keep_and_build）",
                    mk_in(
                        w,
                        cx,
                        match g.dirty_policy {
                            Some(DirtyPolicyV2::Fail) => "fail",
                            Some(DirtyPolicyV2::DiscardAndContinue) => "discard_and_continue",
                            Some(DirtyPolicyV2::KeepAndBuild) => "keep_and_build",
                            None => "",
                        }
                        .into(),
                        "留空继承",
                    ),
                ));
                "git_checkout"
            }
            StepKind::Command(c) => {
                f_vec.push((
                    "命令参数 argv（空格分隔，支持引号）",
                    mk_in(w, cx, c.argv.join(" "), "如 pnpm run build"),
                ));
                f_vec.push((
                    "前置命令 pre_cmd（可选）",
                    mk_in(
                        w,
                        cx,
                        c.pre_cmd.join(" "),
                        "如 pnpm install --frozen-lockfile",
                    ),
                ));
                f_vec.push((
                    "工作目录相对路径 cwd_rel",
                    mk_in(
                        w,
                        cx,
                        c.cwd_rel.clone().unwrap_or_default(),
                        "留空使用仓库根目录",
                    ),
                ));
                f_vec.push((
                    "缓存产物路径 cache_artifact_path",
                    mk_in(
                        w,
                        cx,
                        c.cache_artifact_path.clone().unwrap_or_default(),
                        "如 dist/build/dist.zip",
                    ),
                ));
                f_vec.push((
                    "环境变量 KEY=VALUE（每行一条）",
                    mk_ml(w, cx, format_kv_lines(&c.env), "NODE_ENV=production"),
                ));
                c_vec.push((
                    "启用内容指纹缓存 (use_cache)",
                    std::rc::Rc::new(std::cell::Cell::new(c.use_cache)),
                ));
                "command"
            }
            StepKind::VersionBump(v) => {
                f_vec.push((
                    "版本文件路径 file_path",
                    mk_in(w, cx, v.file_path.clone(), "manifest.config.ts"),
                ));
                f_vec.push((
                    "解析格式（uni_app_manifest_ts / json_manifest）",
                    mk_in(
                        w,
                        cx,
                        match v.format {
                            cicd_v2::VersionFileFormat::UniAppManifestTs => "uni_app_manifest_ts",
                            cicd_v2::VersionFileFormat::JsonManifest => "json_manifest",
                        }
                        .into(),
                        "uni_app_manifest_ts",
                    ),
                ));
                f_vec.push((
                    "提交信息模板 commit_message_template",
                    mk_in(
                        w,
                        cx,
                        v.commit_message_template.clone(),
                        "chore(release): bump ${{ job.id }} to ${{ version.name }}",
                    ),
                ));
                c_vec.push((
                    "递增补丁版本号 (bump_patch)",
                    std::rc::Rc::new(std::cell::Cell::new(v.bump_patch)),
                ));
                c_vec.push((
                    "递增整型版本码 (bump_code)",
                    std::rc::Rc::new(std::cell::Cell::new(v.bump_code)),
                ));
                c_vec.push((
                    "升位后自动 git commit && git push（受推送权限保护）",
                    std::rc::Rc::new(std::cell::Cell::new(v.auto_commit_push)),
                ));
                "version_bump"
            }
            StepKind::ArchivePack(a) => {
                f_vec.push((
                    "源目录 source_path",
                    mk_in(w, cx, a.source_path.clone(), "dist/build/app"),
                ));
                f_vec.push((
                    "输出路径 output_path",
                    mk_in(
                        w,
                        cx,
                        a.output_path.clone(),
                        "${{ env.vars.ARTIFACT_OUT_DIR }}/${{ job.id }}.wgt",
                    ),
                ));
                f_vec.push((
                    "打包格式（zip / wgt）",
                    mk_in(
                        w,
                        cx,
                        match a.format {
                            cicd_v2::ArchiveFormat::Zip => "zip",
                            cicd_v2::ArchiveFormat::Wgt => "wgt",
                        }
                        .into(),
                        "zip",
                    ),
                ));
                f_vec.push((
                    "导出产物键名 artifact_name",
                    mk_in(w, cx, a.artifact_name.clone(), "package"),
                ));
                f_vec.push((
                    "排除模式（逗号分隔）",
                    mk_in(w, cx, a.exclude_patterns.join(","), ".DS_Store,*/.DS_Store"),
                ));
                f_vec.push((
                    "JSON 清洗规则（每行：相对路径 | delete:a,b | require:c,d）",
                    mk_ml(
                        w,
                        cx,
                        format_json_transforms(&a.json_transforms),
                        "manifest.json | delete:plus.distribute | require:id,version.name",
                    ),
                ));
                c_vec.push((
                    "规范化权限 a+rX",
                    std::rc::Rc::new(std::cell::Cell::new(a.normalize_permissions)),
                ));
                c_vec.push((
                    "禁止符号链接",
                    std::rc::Rc::new(std::cell::Cell::new(a.forbid_symlinks)),
                ));
                "archive_pack"
            }
            StepKind::ArtifactVerify(v) => {
                f_vec.push((
                    "待校验制品路径 artifact_path",
                    mk_in(
                        w,
                        cx,
                        v.artifact_path.clone(),
                        "${{ steps.pack.outputs.artifact_path }}",
                    ),
                ));
                f_vec.push((
                    "必需入口文件 required_entry（可选）",
                    mk_in(
                        w,
                        cx,
                        v.required_entry.clone().unwrap_or_default(),
                        "index.html",
                    ),
                ));
                f_vec.push((
                    "入口特征文本 entry_pattern（可选）",
                    mk_in(
                        w,
                        cx,
                        v.entry_pattern.clone().unwrap_or_default(),
                        "可选匹配串",
                    ),
                ));
                f_vec.push((
                    "包内 JSON 文件 archive_json_entry（可选）",
                    mk_in(
                        w,
                        cx,
                        v.archive_json_entry.clone().unwrap_or_default(),
                        "manifest.json",
                    ),
                ));
                f_vec.push((
                    "注册具名产物键 artifact_name（可选）",
                    mk_in(
                        w,
                        cx,
                        v.artifact_name.clone().unwrap_or_default(),
                        "primary",
                    ),
                ));
                f_vec.push((
                    "JSON 断言（每行：path exists | not_exists | non_empty | == val | in a,b）",
                    mk_ml(
                        w,
                        cx,
                        format_json_assertions(&v.json_assertions),
                        "plus.distribute not_exists\nversion.name non_empty",
                    ),
                ));
                c_vec.push((
                    "校验 ZIP/JAR/WGT 魔数与完整性",
                    std::rc::Rc::new(std::cell::Cell::new(v.check_archive)),
                ));
                c_vec.push((
                    "禁止符号链接",
                    std::rc::Rc::new(std::cell::Cell::new(v.forbid_symlinks)),
                ));
                c_vec.push((
                    "计算 MD5 摘要",
                    std::rc::Rc::new(std::cell::Cell::new(v.compute_md5)),
                ));
                "artifact_verify"
            }
            StepKind::SshUpload(u) => {
                f_vec.push((
                    "SSH 连接 ID",
                    mk_in(w, cx, u.connection_id.clone(), "ssh-default"),
                ));
                f_vec.push((
                    "本地产物路径 local_path",
                    mk_in(
                        w,
                        cx,
                        u.local_path.clone(),
                        "${{ steps.verify.outputs.artifact_path }}",
                    ),
                ));
                f_vec.push((
                    "远端暂存文件名后缀（可选）",
                    mk_in(
                        w,
                        cx,
                        u.remote_staging_name.clone().unwrap_or_default(),
                        "留空自动生成",
                    ),
                ));
                "ssh_upload"
            }
            StepKind::SshExec(s) => {
                f_vec.push((
                    "SSH 连接 ID",
                    mk_in(w, cx, s.connection_id.clone(), "ssh-default"),
                ));
                f_vec.push((
                    "部署目标键 target_key",
                    mk_in(w, cx, s.target_key.clone(), "api"),
                ));
                f_vec.push((
                    "远端暂存路径 remote_staged_path",
                    mk_in(
                        w,
                        cx,
                        s.remote_staged_path.clone(),
                        "${{ steps.upload.outputs.remote_staged }}",
                    ),
                ));
                f_vec.push((
                    "交付方式 · 填路径原子落盘，清空后直接传递暂存制品",
                    mk_in(w, cx, s.remote_dest_path.clone().unwrap_or_default(), ""),
                ));
                f_vec.push((
                    "单步远端脚本覆写（可选）",
                    mk_in(
                        w,
                        cx,
                        s.remote_script_override.clone().unwrap_or_default(),
                        "",
                    ),
                ));
                f_vec.push((
                    "脚本参数 JSON 数组 · [] 继承连接，显式空参请勾选下方选项",
                    mk_ml(
                        w,
                        cx,
                        cicd_v2::format_args(&s.remote_script_args),
                        r#"["{target}", "{remote_artifact}"]"#,
                    ),
                ));
                f_vec.push((
                    "续跑回退本地制品 fallback_local_path（可选）",
                    mk_in(
                        w,
                        cx,
                        s.fallback_local_path.clone().unwrap_or_default(),
                        "${{ jobs.<build-job>.artifacts.primary.path }}",
                    ),
                ));
                f_vec.push((
                    "部署后 HTTP 健康检查 URL（可选）",
                    mk_in(
                        w,
                        cx,
                        s.post_deploy_health_url.clone().unwrap_or_default(),
                        "https://example.invalid/health",
                    ),
                ));
                for (label, value) in [
                    ("仅原子落盘，禁用继承脚本", s.delivery.disable_script),
                    ("显式空参，不继承连接参数", s.delivery.clear_args),
                    ("强制清理，失败时暂停下游", s.delivery.require_cleanup),
                    ("失败时保留未消费临时资源", s.delivery.retain_on_failure),
                    ("显示脚本结构化进度事件", s.delivery.progress_events),
                ] {
                    c_vec.push((label, std::rc::Rc::new(std::cell::Cell::new(value))));
                }
                "ssh_exec"
            }
            StepKind::HttpRequest(h) => {
                f_vec.push((
                    "HTTP/Webhook 连接 ID（可选）",
                    mk_in(
                        w,
                        cx,
                        h.connection_id.clone().unwrap_or_default(),
                        "api-default",
                    ),
                ));
                f_vec.push((
                    "方法 (GET/POST/PUT/DELETE)",
                    mk_in(w, cx, h.method.clone(), "POST"),
                ));
                f_vec.push((
                    "URL 或相对路径模板",
                    mk_in(w, cx, h.url.clone(), "/api/v1/upload"),
                ));
                f_vec.push((
                    "请求头 KEY=VALUE（每行一条）",
                    mk_ml(
                        w,
                        cx,
                        format_kv_lines(&h.headers),
                        "Authorization=Bearer ${{ steps.login.outputs.token }}",
                    ),
                ));
                f_vec.push((
                    "JSON 请求体模板（可选）",
                    mk_ml(w, cx, h.body_json.clone().unwrap_or_default(), "{}"),
                ));
                f_vec.push((
                    "期望 HTTP 状态码（逗号分隔）",
                    mk_in(
                        w,
                        cx,
                        h.expected_statuses
                            .iter()
                            .map(u16::to_string)
                            .collect::<Vec<_>>()
                            .join(","),
                        "200,201,204",
                    ),
                ));
                f_vec.push((
                    "JSON 业务断言（每行：path == val | in 0,200 | non_empty）",
                    mk_ml(
                        w,
                        cx,
                        format_json_assertions(&h.json_assertions),
                        "code in 0,200",
                    ),
                ));
                f_vec.push((
                    "提取输出（key=json.path | 环境ID=缺省值，敏感项用 key=secret:json.path）",
                    mk_ml(
                        w,
                        cx,
                        format_extract_outputs(&h.extract_outputs),
                        "token=secret:data.token",
                    ),
                ));
                f_vec.push((
                    "Multipart 文本字段（每行：name=value）",
                    mk_ml(
                        w,
                        cx,
                        h.multipart_fields
                            .iter()
                            .map(|x| format!("{}={}", x.name, x.value))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        "version=${{ version.name }}",
                    ),
                ));
                f_vec.push((
                    "Multipart 文件字段（每行：name=path|mime）",
                    mk_ml(
                        w,
                        cx,
                        h.multipart_files
                            .iter()
                            .map(|x| match &x.content_type {
                                Some(ct) => format!("{}={}|{ct}", x.name, x.path),
                                None => format!("{}={}", x.name, x.path),
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                        "file=${{ steps.verify.outputs.artifact_path }}|application/widget",
                    ),
                ));
                f_vec.push((
                    "就绪轮询（留空关闭，格式：最大秒,间隔秒,重试码...）",
                    mk_in(
                        w,
                        cx,
                        h.wait_until_ready
                            .as_ref()
                            .map(|wt| {
                                format!(
                                    "{},{},{}",
                                    wt.max_wait_secs,
                                    wt.interval_secs,
                                    wt.retry_statuses
                                        .iter()
                                        .map(u16::to_string)
                                        .collect::<Vec<_>>()
                                        .join(",")
                                )
                            })
                            .unwrap_or_default(),
                        "300,3,0,502,503,504",
                    ),
                ));
                "http_request"
            }
            StepKind::ApprovalGate(a) => {
                f_vec.push((
                    "审批提示文案",
                    mk_ml(w, cx, a.message.clone(), "请确认发布范围与回滚方案"),
                ));
                c_vec.push((
                    "仅在正式环境强制拦截",
                    std::rc::Rc::new(std::cell::Cell::new(a.require_in_production_only)),
                ));
                "approval_gate"
            }
            StepKind::LocalScript(l) => {
                f_vec.push((
                    "LocalScript 连接 ID（可选）",
                    mk_in(
                        w,
                        cx,
                        l.connection_id.clone().unwrap_or_default(),
                        "script-default",
                    ),
                ));
                f_vec.push((
                    "本地脚本路径（可选）",
                    mk_in(w, cx, l.script_path.clone().unwrap_or_default(), ""),
                ));
                f_vec.push(("参数列表（空格分隔）", mk_in(w, cx, l.args.join(" "), "")));
                f_vec.push((
                    "或改跑 mise 任务名（可选）",
                    mk_in(w, cx, l.mise_task.clone().unwrap_or_default(), "build"),
                ));
                "local_script"
            }
        };

        let old_cmd_overrides = match &step.kind {
            StepKind::Command(c) => (
                c.workers_override,
                c.node_heap_override_mb,
                c.background_io_override,
            ),
            _ => (None, None, None),
        };
        let err_cell: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let owner = cx.weak_entity();
        let kind_label = step.kind.label();
        let show_ssh_hint = cx.new(|_| false);
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let phases = [
                StepPhase::Auto,
                StepPhase::Preflight,
                StepPhase::Build,
                StepPhase::Verify,
                StepPhase::Deploy,
            ];
            let phase_idx = phases
                .iter()
                .position(|&p| p == phase_cell.get())
                .unwrap_or(0);
            let p_cell = phase_cell.clone();
            let o_ph = owner.clone();
            let o_coe = owner.clone();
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
                        .child(dialog_field("步骤 ID", &id_in))
                        .child(dialog_field("步骤名称", &name_in)),
                );
            if kind_tag == "ssh_exec" {
                let impact_lines: Vec<String> = impact
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                inner = inner.child(shell::dialog_fingerprint_toggle(
                    "ssh-exec-impact-toggle",
                    "查看受影响共享环境与可用变量说明",
                    show_ssh_hint.clone(),
                    vec![],
                    {
                        let mut lines = impact_lines;
                        lines.push("remote_staged = 实际暂存路径".into());
                        lines.push("remote_artifact / artifact = 落盘或直传路径".into());
                        lines.push("remote_app_dir = 应用目录 · target = 目标键 · artifact_name = 文件名".into());
                        lines
                    },
                    cx,
                ));
            }
            if let Some(err_text) = err_cell.borrow().as_ref() {
                inner = inner.child(shell::dialog_notice(
                    "circle-alert",
                    err_text.clone(),
                    shell::Tone::Danger,
                    cx,
                ));
            }
            let mut inner = inner
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .gap_2()
                        .items_center()
                        .child(shell::segmented_bar(
                            "st-phase-seg",
                            &["自动", "预检", "构建", "校验", "发布"],
                            phase_idx,
                            move |ix, w, cx| {
                                if let Some(&ph) = phases.get(ix) {
                                    p_cell.set(ph);
                                }
                                let _ = o_ph.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            },
                        ))
                        .child(
                            Checkbox::new("st-coe")
                                .label("失败继续")
                                .checked(coe_cell.get())
                                .on_click({
                                    let cc = coe_cell.clone();
                                    move |on: &bool, w, cx| {
                                        cc.set(*on);
                                        let _ = o_coe.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .flex_shrink_0()
                        .gap_2()
                        .child(dialog_field("执行条件（可选）", &cond_in))
                        .child(dialog_field("超时秒数（可选）", &timeout_in)),
                );

            for (lbl, inp) in &f_vec {
                inner = inner.child(dialog_field_any(*lbl, inp));
            }
            for (ci, (lbl, cell)) in c_vec.iter().enumerate() {
                let cc = cell.clone();
                let o_opt = owner.clone();
                inner = inner.child(
                    div().w_full().min_w_0().flex_shrink_0().child(
                        Checkbox::new(SharedString::from(format!("st-bool-opt-{kind_tag}-{ci}")))
                            .label(*lbl)
                            .checked(cell.get())
                            .on_click(move |on: &bool, w, cx| {
                                cc.set(*on);
                                let _ = o_opt.update(cx, |_, cx| cx.notify());
                                w.refresh();
                            }),
                    ),
                );
            }
            let form = div()
                .id("edit-step-form-scroll")
                .w_full()
                .max_h(px(500.))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .pr_1()
                .child(inner);

            let o = owner.clone();
            let jid = job_id.clone();
            let old_sid = step_id.clone();
            let id_i = id_in.clone();
            let nm_i = name_in.clone();
            let cd_i = cond_in.clone();
            let to_i = timeout_in.clone();
            let p_ok = phase_cell.clone();
            let coe_ok = coe_cell.clone();
            let fs = f_vec.clone();
            let cs = c_vec.clone();
            let err_c = err_cell.clone();

            dialog
                .title(format!("编辑步骤 · {kind_label}"))
                .description(if kind_tag == "ssh_exec" {
                    "更改将影响引用该步骤的共享环境，保存不执行发布；可展开上方提示查看环境与变量。"
                } else {
                    "支持环境变量、凭据引用、步骤输出与版本表达式。"
                })
                .width(px(800.))
                .child(form)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("st-dlg-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("st-dlg-save")
                                .small()
                                .primary()
                                .label("保存步骤")
                                .on_click(move |_, w, cx| {
                                    let new_id = id_i.read(cx).value().trim().to_owned();
                                    let new_name = nm_i.read(cx).value().trim().to_owned();
                                    if new_id.is_empty() || new_name.is_empty() {
                                        *err_c.borrow_mut() =
                                            Some("步骤 ID 与步骤名称不能为空".to_owned());
                                        let _ = o.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                        return;
                                    }
                                    if new_id != old_sid {
                                        let dup = o
                                            .update(cx, |v, _| {
                                                v.ops
                                                    .as_ref()
                                                    .and_then(|ops| ops.cicd.active_pipeline())
                                                    .and_then(|p| {
                                                        p.jobs.iter().find(|j| j.id == jid)
                                                    })
                                                    .is_some_and(|j| {
                                                        j.steps.iter().any(|s| s.id == new_id)
                                                    })
                                            })
                                            .unwrap_or(false);
                                        if dup {
                                            *err_c.borrow_mut() = Some(format!(
                                                "步骤 ID 「{new_id}」在当前节点内已存在，请使用其他标识"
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
                                    let cval = |i: usize| -> bool {
                                        cs.get(i).is_some_and(|(_, c)| c.get())
                                    };
                                    let reject=|err:String,w:&mut Window,cx:&mut App| {
                                        *err_c.borrow_mut()=Some(err);
                                        let _=o.update(cx,|_,cx|cx.notify());w.refresh();
                                    };
                                    if kind_tag=="ssh_exec" && (cval(0)&&fval(3).trim().is_empty() || !fval(3).trim().is_empty() && fval(2).trim().is_empty()){
                                        reject("请核对暂存、落盘路径与仅落盘选项".into(),w,cx);return;
                                    }
                                    let new_kind = match kind_tag {
                                        "git_checkout" => StepKind::GitCheckout(cicd_v2::GitCheckoutStep {
                                            pull_before_build: match fval(0).trim() {
                                                "true" => Some(true),
                                                "false" => Some(false),
                                                _ => None,
                                            },
                                            dirty_policy: match fval(1).trim() {
                                                "fail" => Some(DirtyPolicyV2::Fail),
                                                "discard_and_continue" => {
                                                    Some(DirtyPolicyV2::DiscardAndContinue)
                                                }
                                                "keep_and_build" => {
                                                    Some(DirtyPolicyV2::KeepAndBuild)
                                                }
                                                _ => None,
                                            },
                                        }),
                                        "command" => StepKind::Command(cicd_v2::CommandStep {
                                            argv: split_argv(&fval(0)),
                                            pre_cmd: split_argv(&fval(1)),
                                            cwd_rel: non_empty_opt(&fval(2)),
                                            cache_artifact_path: non_empty_opt(&fval(3)),
                                            env: parse_kv_lines(&fval(4)),
                                            use_cache: cval(0),
                                            workers_override: old_cmd_overrides.0,
                                            node_heap_override_mb: old_cmd_overrides.1,
                                            background_io_override: old_cmd_overrides.2,
                                        }),
                                        "version_bump" => {
                                            let fmt = if fval(1).trim() == "json_manifest" {
                                                cicd_v2::VersionFileFormat::JsonManifest
                                            } else {
                                                cicd_v2::VersionFileFormat::UniAppManifestTs
                                            };
                                            StepKind::VersionBump(cicd_v2::VersionBumpStep {
                                                file_path: fval(0).trim().to_owned(),
                                                format: fmt,
                                                commit_message_template: fval(2).trim().to_owned(),
                                                bump_patch: cval(0),
                                                bump_code: cval(1),
                                                auto_commit_push: cval(2),
                                            })
                                        }
                                        "archive_pack" => {
                                            let fmt = if fval(2).trim().eq_ignore_ascii_case("wgt") {
                                                cicd_v2::ArchiveFormat::Wgt
                                            } else {
                                                cicd_v2::ArchiveFormat::Zip
                                            };
                                            StepKind::ArchivePack(cicd_v2::ArchivePackStep {
                                                source_path: fval(0).trim().to_owned(),
                                                output_path: fval(1).trim().to_owned(),
                                                format: fmt,
                                                artifact_name: fval(3).trim().to_owned(),
                                                exclude_patterns: parse_csv(&fval(4)),
                                                json_transforms: parse_json_transforms(&fval(5)),
                                                normalize_permissions: cval(0),
                                                forbid_symlinks: cval(1),
                                            })
                                        }
                                        "artifact_verify" => {
                                            StepKind::ArtifactVerify(cicd_v2::ArtifactVerifyStep {
                                                artifact_path: fval(0).trim().to_owned(),
                                                required_entry: non_empty_opt(&fval(1)),
                                                entry_pattern: non_empty_opt(&fval(2)),
                                                archive_json_entry: non_empty_opt(&fval(3)),
                                                artifact_name: non_empty_opt(&fval(4)),
                                                json_assertions: parse_json_assertions(&fval(5)),
                                                check_archive: cval(0),
                                                forbid_symlinks: cval(1),
                                                compute_md5: cval(2),
                                            })
                                        }
                                        "ssh_upload" => StepKind::SshUpload(cicd_v2::SshUploadStep {
                                            connection_id: fval(0).trim().to_owned(),
                                            local_path: fval(1).trim().to_owned(),
                                            remote_staging_name: non_empty_opt(&fval(2)),
                                        }),
                                        "ssh_exec" => StepKind::SshExec(cicd_v2::SshExecStep {
                    delivery: cicd_v2::DeliveryPolicy{disable_script:cval(0),clear_args:cval(1),require_cleanup:cval(2),retain_on_failure:cval(3),progress_events:cval(4)},
                                            connection_id: fval(0).trim().to_owned(),
                                            target_key: fval(1).trim().to_owned(),
                                            remote_staged_path: fval(2).trim().to_owned(),
                                            remote_dest_path: non_empty_opt(&fval(3)),
                                            remote_script_override: non_empty_opt(&fval(4)),
                                            remote_script_args: match cicd_v2::parse_args(&fval(5)){
                                                Ok(a) if !cval(1)||a.is_empty()=>a,
                                                Ok(_)=>{reject("显式空参时请清空参数数组".into(),w,cx);return;},
                                                Err(e)=>{reject(e,w,cx);return;}
                                            },
                                            fallback_local_path: non_empty_opt(&fval(6)),
                                            post_deploy_health_url: non_empty_opt(&fval(7)),
                                        }),
                                        "http_request" => {
                                            if let Err(e)=check_http_fields(fval){reject(e,w,cx);return;}
                                            let statuses = parse_u16_csv(&fval(5));
                                            let mp_fields = parse_kv_lines(&fval(8))
                                                .into_iter()
                                                .map(|(name, value)| cicd_v2::MultipartField {
                                                    name,
                                                    value,
                                                })
                                                .collect();
                                            let mp_files = parse_lines(&fval(9))
                                                .into_iter()
                                                .filter_map(|line| {
                                                    let (name, rest) = line.split_once('=')?;
                                                    let (path, ct) = match rest.split_once('|') {
                                                        Some((p, m)) => (
                                                            p.trim().to_owned(),
                                                            non_empty_opt(m),
                                                        ),
                                                        None => (rest.trim().to_owned(), None),
                                                    };
                                                    Some(cicd_v2::MultipartFile {
                                                        name: name.trim().to_owned(),
                                                        path,
                                                        content_type: ct,
                                                    })
                                                })
                                                .collect();
                                            let wait_raw = fval(10);
                                            let wait_until_ready = if wait_raw.trim().is_empty() {
                                                None
                                            } else {
                                                let nums = parse_u16_csv(&wait_raw);
                                                Some(cicd_v2::HttpWaitPolicy {
                                                    max_wait_secs: nums
                                                        .first()
                                                        .copied()
                                                        .map(u64::from)
                                                        .unwrap_or(300),
                                                    interval_secs: nums
                                                        .get(1)
                                                        .copied()
                                                        .map(u64::from)
                                                        .unwrap_or(3),
                                                    retry_statuses: if nums.len() > 2 {
                                                        nums[2..].to_vec()
                                                    } else {
                                                        vec![0, 502, 503, 504]
                                                    },
                                                })
                                            };
                                            StepKind::HttpRequest(cicd_v2::HttpRequestStep {
                                                connection_id: non_empty_opt(&fval(0)),
                                                method: {
                                                    let m = fval(1).trim().to_ascii_uppercase();
                                                    if m.is_empty() { "GET".into() } else { m }
                                                },
                                                url: fval(2).trim().to_owned(),
                                                headers: parse_kv_lines(&fval(3)),
                                                body_json: non_empty_opt(&fval(4)),
                                                expected_statuses: if statuses.is_empty() {
                                                    vec![200, 201, 204]
                                                } else {
                                                    statuses
                                                },
                                                json_assertions: parse_json_assertions(&fval(6)),
                                                extract_outputs: parse_extract_outputs(&fval(7)),
                                                multipart_fields: mp_fields,
                                                multipart_files: mp_files,
                                                wait_until_ready,
                                            })
                                        }
                                        "approval_gate" => {
                                            StepKind::ApprovalGate(cicd_v2::ApprovalGateStep {
                                                message: fval(0).trim().to_owned(),
                                                require_in_production_only: cval(0),
                                            })
                                        }
                                        _ => StepKind::LocalScript(cicd_v2::LocalScriptStep {
                                            connection_id: non_empty_opt(&fval(0)),
                                            script_path: non_empty_opt(&fval(1)),
                                            args: split_argv(&fval(2)),
                                            mise_task: non_empty_opt(&fval(3)),
                                        }),
                                    };
                                    if let StepKind::HttpRequest(h)=&new_kind && let Err(e)=gitspace_workspace::cicd::v2::settings::validate_http(h) {
                                        reject(e.to_string(),w,cx);return;
                                    }
                                    let condition = non_empty_opt(&cd_i.read(cx).value());
                                    let timeout=to_i.read(cx).value();
                                    let timeout_secs = timeout.trim().parse().ok();
                                    if !timeout.trim().is_empty() && timeout_secs.is_none_or(|n|n==0){
                                        reject("超时秒数须为正整数或留空".into(),w,cx);return;
                                    }
                                    let phase = p_ok.get();
                                    let continue_on_error = coe_ok.get();
                                    w.close_dialog(cx);
                                    let _ = o.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(p) = ops.cicd.active_pipeline_mut()
                                            && let Some(j) = p.jobs.iter_mut().find(|x| x.id == jid)
                                            && let Some(s) =
                                                j.steps.iter_mut().find(|x| x.id == old_sid)
                                        {
                                            s.id = new_id.clone();
                                            s.name = new_name;
                                            s.phase = phase;
                                            s.condition = condition;
                                            s.timeout_secs = timeout_secs;
                                            s.continue_on_error = continue_on_error;
                                            s.kind = new_kind;
                                            ops.cicd.expanded_step_id = Some(new_id);
                                        }
                                        v.persist_cicd_config_v2("已保存步骤参数", cx);
                                    });
                                }),
                        ),
                )
        });
    }
}
