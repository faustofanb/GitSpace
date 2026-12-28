//! DAG 编排工作台检查器配置弹窗（流水线 / 节点 / 仓库绑定 / 产物 / 步骤）。

use super::*;

impl WorkspacePreview {
    /// 弹窗：编辑当前流水线名称与描述。
    pub(super) fn open_edit_pipeline_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn open_add_pipeline_input_dialog(&self, w: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn open_edit_job_meta_dialog(
        &self,
        job_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(super) fn open_edit_repo_binding_dialog(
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
    pub(super) fn open_add_artifact_dialog(
        &self,
        job_id: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
    pub(super) fn open_edit_step_dialog(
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
                f_vec.push((
                    "Node 堆上限覆写 node_heap_override_mb（MiB，留空继承全局）",
                    mk_in(
                        w,
                        cx,
                        c.node_heap_override_mb
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        "留空继承全局 node_heap_mb（512..=16384，如 8192）",
                    ),
                ));
                f_vec.push((
                    "并发线程覆写 workers_override（留空继承全局）",
                    mk_in(
                        w,
                        cx,
                        c.workers_override
                            .map(|v| v.to_string())
                            .unwrap_or_default(),
                        "留空继承全局 build_workers（1..=8）",
                    ),
                ));
                f_vec.push((
                    "后台低优先级 I/O 覆写 background_io_override（true / false / 留空继承）",
                    mk_in(
                        w,
                        cx,
                        c.background_io_override
                            .map(|b| b.to_string())
                            .unwrap_or_default(),
                        "留空继承全局（true / false）",
                    ),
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
                                        "command" => {
                                            let node_heap_override_mb = match parse_opt_usize_range(
                                                &fval(5),
                                                512,
                                                16384,
                                                "Node 堆上限覆写",
                                            ) {
                                                Ok(v) => v,
                                                Err(e) => {
                                                    reject(e, w, cx);
                                                    return;
                                                }
                                            };
                                            let workers_override = match parse_opt_usize_range(
                                                &fval(6),
                                                1,
                                                8,
                                                "并发线程覆写",
                                            ) {
                                                Ok(v) => v,
                                                Err(e) => {
                                                    reject(e, w, cx);
                                                    return;
                                                }
                                            };
                                            let background_io_override =
                                                match parse_opt_bool(&fval(7), "后台低优先级 I/O 覆写")
                                                {
                                                    Ok(v) => v,
                                                    Err(e) => {
                                                        reject(e, w, cx);
                                                        return;
                                                    }
                                                };
                                            StepKind::Command(cicd_v2::CommandStep {
                                                argv: split_argv(&fval(0)),
                                                pre_cmd: split_argv(&fval(1)),
                                                cwd_rel: non_empty_opt(&fval(2)),
                                                cache_artifact_path: non_empty_opt(&fval(3)),
                                                env: parse_kv_lines(&fval(4)),
                                                use_cache: cval(0),
                                                workers_override,
                                                node_heap_override_mb,
                                                background_io_override,
                                            })
                                        }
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

/// 解析可选的带上下界整数配置项（留空返回 `None`）。
pub(super) fn parse_opt_usize_range(
    raw: &str,
    min: usize,
    max: usize,
    label: &str,
) -> Result<Option<usize>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val = trimmed
        .parse::<usize>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| format!("{label}须为 {min}..={max} 的整数或留空"))?;
    Ok(Some(val))
}

/// 解析可选的布尔覆写配置项（忽略前后空白与大小写，留空返回 `None`）。
pub(super) fn parse_opt_bool(raw: &str, label: &str) -> Result<Option<bool>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.eq_ignore_ascii_case("true") {
        Ok(Some(true))
    } else if trimmed.eq_ignore_ascii_case("false") {
        Ok(Some(false))
    } else {
        Err(format!("{label}须为 true、false 或留空"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn parse_opt_usize_range_validates_empty_and_bounds() {
        assert_eq!(parse_opt_usize_range("", 512, 16384, "堆"), Ok(None));
        assert_eq!(parse_opt_usize_range("   ", 512, 16384, "堆"), Ok(None));
        assert_eq!(
            parse_opt_usize_range("8192", 512, 16384, "堆"),
            Ok(Some(8192))
        );
        assert_eq!(
            parse_opt_usize_range("512", 512, 16384, "堆"),
            Ok(Some(512))
        );
        assert_eq!(
            parse_opt_usize_range("16384", 512, 16384, "堆"),
            Ok(Some(16384))
        );
        assert_eq!(
            parse_opt_usize_range("511", 512, 16384, "堆"),
            Err("堆须为 512..=16384 的整数或留空".into())
        );
        assert_eq!(
            parse_opt_usize_range("16385", 512, 16384, "堆"),
            Err("堆须为 512..=16384 的整数或留空".into())
        );
        assert_eq!(
            parse_opt_usize_range("abc", 1, 8, "并发"),
            Err("并发须为 1..=8 的整数或留空".into())
        );
    }

    #[::core::prelude::v1::test]
    fn parse_opt_bool_handles_empty_case_and_invalid() {
        assert_eq!(parse_opt_bool("", "后台IO"), Ok(None));
        assert_eq!(parse_opt_bool("  ", "后台IO"), Ok(None));
        assert_eq!(parse_opt_bool("true", "后台IO"), Ok(Some(true)));
        assert_eq!(parse_opt_bool(" TRUE ", "后台IO"), Ok(Some(true)));
        assert_eq!(parse_opt_bool("false", "后台IO"), Ok(Some(false)));
        assert_eq!(parse_opt_bool("False", "后台IO"), Ok(Some(false)));
        assert_eq!(
            parse_opt_bool("yes", "后台IO"),
            Err("后台IO须为 true、false 或留空".into())
        );
    }
}
