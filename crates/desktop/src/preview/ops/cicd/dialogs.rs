//! CI/CD 构建目标、部署环境与并发资源配置弹窗。

use super::*;

impl WorkspacePreview {
    /// 打开单仓 CI/CD 构建与产物配置弹窗。
    pub(super) fn edit_cicd_target(&self, idx: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.targets.get(idx))
            .cloned()
        else {
            return;
        };
        let label_in = cx.new(|cx| InputState::new(w, cx).default_value(target.label.clone()));
        let pre_build_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.pre_build_cmd.join(" "))
                .placeholder(
                    "可选前置命令，如 pnpm run build:deps（留空自动识别 monorepo build:deps）",
                )
        });
        let build_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.build_cmd.join(" "))
                .placeholder("如 mvn -B clean package -Dmaven.test.skip=true")
        });
        let art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.artifact_path.clone())
                .placeholder("相对工作树路径，支持末段 * 通配，如 target/*.jar")
        });
        let extra_label_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_label.clone().unwrap_or_default())
                .placeholder("留空表示无附属产物（如更新包）")
        });
        let extra_cmd_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_build_cmd.join(" "))
                .placeholder("附属产物构建命令")
        });
        let extra_art_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.extra_artifact_path.clone())
                .placeholder("附属产物相对路径")
        });
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_target_key.clone())
                .placeholder("{target} 传参标识")
        });
        let dep_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_cmd_override.join(" "))
                .placeholder("留空继承环境默认发布脚本与参数")
        });
        let dev_br_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.dev_branch.clone().unwrap_or_default())
                .placeholder("默认开发分支（如 main / develop）")
        });
        let remote_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_name.clone())
                .placeholder("origin")
        });
        let reusable_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.reusable_deploy_dir.clone().unwrap_or_default())
                .placeholder("可选未纳管独立部署克隆目录（节省磁盘空间）")
        });
        let req_entry_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.verify_required_entry.clone().unwrap_or_default())
                .placeholder("如 index.html")
        });
        let entry_pat_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.verify_entry_pattern.clone().unwrap_or_default())
                .placeholder("如 /app/ 资源前缀")
        });
        let rdest_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_dest_path.clone().unwrap_or_default())
                .placeholder("支持 {remote_app_dir} / {target} / {env} / {artifact_name}")
        });
        let rscript_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_script_override.clone().unwrap_or_default())
                .placeholder("留空继承环境默认远端部署脚本")
        });
        let rargs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.remote_script_args_override.join(" "))
                .placeholder("留空继承环境默认远端参数模板")
        });
        let rhealth_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.post_deploy_health_url.clone().unwrap_or_default())
                .placeholder("留空继承环境健康检查 URL")
        });
        let deploy_order_in =
            cx.new(|cx| InputState::new(w, cx).default_value(target.deploy_order.to_string()));
        let deploy_deps_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.deploy_depends_on.join(", "))
                .placeholder("前置发布目标 ID，逗号分隔（如 backend-api）")
        });
        let build_deps_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(target.build_depends_on.join(", "))
                .placeholder("前置构建目标 ID，逗号分隔（留空可并行构建）")
        });
        let stage_state = std::rc::Rc::new(std::cell::Cell::new(target.deploy_stage));
        let verify_state = std::rc::Rc::new(std::cell::Cell::new(target.verify_archive));
        let req_pri_state = std::rc::Rc::new(std::cell::Cell::new(target.extra_requires_primary));
        let zip_state = std::rc::Rc::new(std::cell::Cell::new(target.package_as_zip));
        let nosym_state = std::rc::Rc::new(std::cell::Cell::new(target.forbid_symlinks));
        let cache_state = std::rc::Rc::new(std::cell::Cell::new(target.use_build_cache));
        let pull_state = std::rc::Rc::new(std::cell::Cell::new(target.pull_before_primary_build));
        let dirty_state = std::rc::Rc::new(std::cell::Cell::new(target.dirty_branch_policy));
        let owner = cx.weak_entity();
        let repo_rel = target.repo_rel.clone();
        let repo_label = match self.workspace_root_path() {
            Some(root) => crate::preview::format_repo_key_display(root, &repo_rel),
            None => repo_rel.clone(),
        };
        let repo_root_for_pick = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.choices.get(&target.repo_rel))
            .map(|c| c.repo_root.clone());
        let inherited_summary = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.current_env_preview())
            .map(|pv| {
                let s = &pv.server;
                format!(
                    "当前环境继承：{}@{}:{} · 上传 {} · 脚本 {}",
                    s.user.trim(),
                    s.host.trim(),
                    s.port,
                    s.remote_upload_dir,
                    if s.remote_script.trim().is_empty() {
                        "(未配置)"
                    } else {
                        s.remote_script.trim()
                    }
                )
            })
            .unwrap_or_else(|| "当前环境尚未配置原生 SSH/SCP 服务器信息".into());
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, verify_s, req_s, zip_s, nosym_s, cache_s, pull_s, dirty_s, stage_s) = (
                owner.clone(),
                verify_state.clone(),
                req_pri_state.clone(),
                zip_state.clone(),
                nosym_state.clone(),
                cache_state.clone(),
                pull_state.clone(),
                dirty_state.clone(),
                stage_state.clone(),
            );
            let (do_i, dd_i, bd_i) = (
                deploy_order_in.clone(),
                deploy_deps_in.clone(),
                build_deps_in.clone(),
            );
            let (l, pb, b, a, el, ec, ea, k, d) = (
                label_in.clone(),
                pre_build_in.clone(),
                build_in.clone(),
                art_in.clone(),
                extra_label_in.clone(),
                extra_cmd_in.clone(),
                extra_art_in.clone(),
                key_in.clone(),
                dep_in.clone(),
            );
            let (db_i, rm_i, rd_i, re_i, ep_i, rds_i, rsc_i, ra_i, rh_i) = (
                dev_br_in.clone(),
                remote_in.clone(),
                reusable_dir_in.clone(),
                req_entry_in.clone(),
                entry_pat_in.clone(),
                rdest_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                rhealth_in.clone(),
            );
            let field = |name: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(name),
                    )
                    .child(Input::new(input).small())
            };
            let v_chk = verify_s.clone();
            let r_chk = req_s.clone();
            let z_chk = zip_s.clone();
            let ns_chk = nosym_s.clone();
            let ca_chk = cache_s.clone();
            let (owner_pick1, owner_pick2, owner_pick3) =
                (owner.clone(), owner.clone(), owner.clone());
            let (art_pick, ex_art_pick, rdir_pick) =
                (art_in.clone(), extra_art_in.clone(), reusable_dir_in.clone());
            let (rr1, rr2) = (repo_root_for_pick.clone(), repo_root_for_pick.clone());
            let inh_line = inherited_summary.clone();
            let pull_cur = pull_s.get();
            let (pull_c1, pull_c2, pull_c3) = (pull_s.clone(), pull_s.clone(), pull_s.clone());
            let (o_pull1, o_pull2, o_pull3) = (owner.clone(), owner.clone(), owner.clone());
            let dirty_cur = dirty_s.get();
            let (dc0, dc1, dc2, dc3) = (
                dirty_s.clone(),
                dirty_s.clone(),
                dirty_s.clone(),
                dirty_s.clone(),
            );
            let (od0, od1, od2, od3) = (owner.clone(), owner.clone(), owner.clone(), owner.clone());
            let body = v_flex()
                .id("cicd-target-form")
                .w_full()
                .max_h(px(460.))
                .overflow_y_scroll()
                .pr_2()
                .gap_2p5()
                .child(field("显示名称", &label_in))
                .child(field(
                    "前置构建命令（可选，如 pnpm run build:deps）",
                    &pre_build_in,
                ))
                .child(field("主构建命令（空格分隔参数，不经 shell）", &build_in))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(div().flex_1().child(field("主产物相对路径（支持末段 * 通配）", &art_in)))
                        .child(
                            Button::new("cicd-t-pick-art")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = art_pick.clone();
                                    let base = rr1.clone();
                                    let _ = owner_pick1.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            true,
                                            true,
                                            "选择主构建产物文件或目录",
                                            base,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            Checkbox::new("cicd-t-verify")
                                .label("校验归档头 / 目录非空")
                                .checked(verify_s.get())
                                .on_click(move |checked, _, _| v_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-zip")
                                .label("目录自动打 ZIP")
                                .checked(zip_s.get())
                                .on_click(move |checked, _, _| z_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-nosym")
                                .label("禁止符号链接")
                                .checked(nosym_s.get())
                                .on_click(move |checked, _, _| ns_chk.set(*checked)),
                        )
                        .child(
                            Checkbox::new("cicd-t-cache")
                                .label("内容指纹缓存")
                                .checked(cache_s.get())
                                .on_click(move |checked, _, _| ca_chk.set(*checked)),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().child(field("必需入口文件（可选）", &req_entry_in)))
                        .child(div().flex_1().child(field("入口特征文本（可选）", &entry_pat_in))),
                )
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("发布分支与独立部署目录"),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().child(field("默认开发分支", &dev_br_in)))
                        .child(div().w(px(120.)).child(field("远端名", &remote_in))),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("主检出构建前拉取远程"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-inherit",
                                        pull_cur.is_none(),
                                        cx,
                                    )
                                    .child("继承工作区默认")
                                    .on_click(move |_, _, cx| {
                                        pull_c1.set(None);
                                        let _ = o_pull1.update(cx, |_, cx| cx.notify());
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-on",
                                        pull_cur == Some(true),
                                        cx,
                                    )
                                    .child("始终拉取")
                                    .on_click(move |_, _, cx| {
                                        pull_c2.set(Some(true));
                                        let _ = o_pull2.update(cx, |_, cx| cx.notify());
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-pull-off",
                                        pull_cur == Some(false),
                                        cx,
                                    )
                                    .child("不拉取")
                                    .on_click(move |_, _, cx| {
                                        pull_c3.set(Some(false));
                                        let _ = o_pull3.update(cx, |_, cx| cx.notify());
                                    }),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("未提交变更处理（单仓覆写）"),
                        )
                        .child(
                            shell::segmented_wrap(cx)
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-inherit",
                                        dirty_cur.is_none(),
                                        cx,
                                    )
                                    .child("继承工作区默认")
                                    .on_click(move |_, w, cx| {
                                        dc0.set(None);
                                        let _ = od0.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-fail",
                                        dirty_cur == Some(DirtyBranchPolicy::Fail),
                                        cx,
                                    )
                                    .child("直接失败")
                                    .on_click(move |_, w, cx| {
                                        dc1.set(Some(DirtyBranchPolicy::Fail));
                                        let _ = od1.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-discard",
                                        dirty_cur == Some(DirtyBranchPolicy::DiscardAndContinue),
                                        cx,
                                    )
                                    .child("丢弃继续")
                                    .on_click(move |_, w, cx| {
                                        dc2.set(Some(DirtyBranchPolicy::DiscardAndContinue));
                                        let _ = od2.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                )
                                .child(
                                    shell::segmented_item(
                                        "cicd-t-dirty-keep",
                                        dirty_cur == Some(DirtyBranchPolicy::KeepAndBuild),
                                        cx,
                                    )
                                    .child("保留构建")
                                    .on_click(move |_, w, cx| {
                                        dc3.set(Some(DirtyBranchPolicy::KeepAndBuild));
                                        let _ = od3.update(cx, |_, cx| cx.notify());
                                        w.refresh();
                                    }),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(
                            div()
                                .flex_1()
                                .child(field("独立部署克隆目录（可选，节省工作树空间）", &reusable_dir_in)),
                        )
                        .child(
                            Button::new("cicd-t-pick-rdir")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = rdir_pick.clone();
                                    let _ = owner_pick2.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            false,
                                            true,
                                            "选择独立部署克隆目录",
                                            None,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("远端 CD 覆写（留空继承环境配置）"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .child(inh_line),
                )
                .child(field("发布目标标识 {target}", &key_in))
                .child(field("服务器最终原子落盘路径（可选）", &rdest_in))
                .child(field("单仓远端部署脚本覆写（可选）", &rscript_in))
                .child(field("单仓远端参数模板覆写（可选）", &rargs_in))
                .child(field("单仓健康检查 URL 覆写（可选）", &rhealth_in))
                .child(field("单仓本地发布命令覆写（可选）", &dep_in))
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("流水线编排与依赖"),
                )
                .child({
                    let cur_stage = stage_s.get();
                    v_flex().gap_1().child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("发布阶段角色"),
                    ).child(
                        shell::segmented_wrap(cx).children(DeployStage::ALL.into_iter().map(
                            |st| {
                                let sc = stage_s.clone();
                                let o_st = owner.clone();
                                shell::segmented_item(
                                    SharedString::from(format!("cicd-t-stage-{}", st.rank())),
                                    cur_stage == st,
                                    cx,
                                )
                                .child(st.short_label())
                                .on_click(move |_, w, cx| {
                                    sc.set(st);
                                    let _ = o_st.update(cx, |_, cx| cx.notify());
                                    w.refresh();
                                })
                            },
                        )),
                    )
                })
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().w(px(140.)).child(field("同阶段顺序（越小越先）", &deploy_order_in)))
                        .child(div().flex_1().child(field("发布前置依赖 ID（逗号分隔）", &deploy_deps_in))),
                )
                .child(field("构建前置依赖 ID（逗号分隔，留空并行）", &build_deps_in))
                .child(
                    div()
                        .pt_1()
                        .border_t_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("附属产物（可选）"),
                )
                .child(field("附属产物名称（可选，留空禁用）", &extra_label_in))
                .child(field("附属构建命令（可选）", &extra_cmd_in))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_end()
                        .child(
                            div()
                                .flex_1()
                                .child(field("附属产物相对路径（可选）", &extra_art_in)),
                        )
                        .child(
                            Button::new("cicd-t-pick-eart")
                                .small()
                                .outline()
                                .label("选取…")
                                .on_click(move |_, w, cx| {
                                    let inp = ex_art_pick.clone();
                                    let base = rr2.clone();
                                    let _ = owner_pick3.update(cx, |v, cx| {
                                        v.pick_path_into_input(
                                            inp,
                                            true,
                                            true,
                                            "选择附属产物文件或目录",
                                            base,
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
                .child(
                    Checkbox::new("cicd-t-req-pri")
                        .label("勾选附属时联动勾选主产物")
                        .checked(req_s.get())
                        .on_click(move |checked, _, _| r_chk.set(*checked)),
                );
            dialog
                .title(format!("单仓 CI/CD 配置 · {repo_label}"))
                .description("支持占位符 {env} {target} {artifact} {remote_artifact} {remote_staged} {extra_artifact} {worktree} {branch} {commit} {dry_run_flag}。")
                .width(px(640.))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-t-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-t-save")
                                .small()
                                .primary()
                                .label("保存配置")
                                .on_click(move |_, w, cx| {
                                    let (lb, pre_bd, bd, ar, exl, exc, exa, ky, dp) = (
                                        l.read(cx).value().trim().to_owned(),
                                        split_argv(&pb.read(cx).value()),
                                        split_argv(&b.read(cx).value()),
                                        a.read(cx).value().trim().to_owned(),
                                        el.read(cx).value().trim().to_owned(),
                                        split_argv(&ec.read(cx).value()),
                                        ea.read(cx).value().trim().to_owned(),
                                        k.read(cx).value().trim().to_owned(),
                                        split_argv(&d.read(cx).value()),
                                    );
                                    let (dev_br, rname, rdir, req_e, epat, rdest, rsc, rargs, rh) = (
                                        db_i.read(cx).value().trim().to_owned(),
                                        rm_i.read(cx).value().trim().to_owned(),
                                        rd_i.read(cx).value().trim().to_owned(),
                                        re_i.read(cx).value().trim().to_owned(),
                                        ep_i.read(cx).value().trim().to_owned(),
                                        rds_i.read(cx).value().trim().to_owned(),
                                        rsc_i.read(cx).value().trim().to_owned(),
                                        split_argv(&ra_i.read(cx).value()),
                                        rh_i.read(cx).value().trim().to_owned(),
                                    );
                                    let ver = verify_s.get();
                                    let rp = req_s.get();
                                    let pk_zip = zip_s.get();
                                    let nosym = nosym_s.get();
                                    let ucache = cache_s.get();
                                    let pull_override = pull_s.get();
                                    let dirty_override = dirty_s.get();
                                    let stage_val = stage_s.get();
                                    let order_val = do_i
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<i32>()
                                        .unwrap_or(0);
                                    let deploy_deps: Vec<String> = dd_i
                                        .read(cx)
                                        .value()
                                        .split([',', '，', ' '])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    let build_deps: Vec<String> = bd_i
                                        .read(cx)
                                        .value()
                                        .split([',', '，', ' '])
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_owned)
                                        .collect();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(t) = ops.cicd.config.targets.get_mut(idx)
                                        {
                                            if !lb.is_empty() {
                                                t.label = lb;
                                            }
                                            t.pre_build_cmd = pre_bd;
                                            t.build_cmd = bd;
                                            t.artifact_path = ar;
                                            t.extra_label = (!exl.is_empty()).then_some(exl);
                                            t.extra_build_cmd = exc;
                                            t.extra_artifact_path = exa;
                                            t.deploy_target_key = ky;
                                            t.deploy_cmd_override = dp;
                                            t.verify_archive = ver;
                                            t.extra_requires_primary = rp;
                                            t.package_as_zip = pk_zip;
                                            t.forbid_symlinks = nosym;
                                            t.use_build_cache = ucache;
                                            t.pull_before_primary_build = pull_override;
                                            t.dirty_branch_policy = dirty_override;
                                            t.deploy_stage = stage_val;
                                            t.deploy_order = order_val;
                                            t.deploy_depends_on = deploy_deps;
                                            t.build_depends_on = build_deps;
                                            t.dev_branch = (!dev_br.is_empty()).then_some(dev_br);
                                            t.remote_name = if rname.is_empty() {
                                                "origin".into()
                                            } else {
                                                rname
                                            };
                                            t.reusable_deploy_dir =
                                                (!rdir.is_empty()).then_some(rdir);
                                            t.verify_required_entry =
                                                (!req_e.is_empty()).then_some(req_e);
                                            t.verify_entry_pattern =
                                                (!epat.is_empty()).then_some(epat);
                                            t.remote_dest_path =
                                                (!rdest.is_empty()).then_some(rdest);
                                            t.remote_script_override =
                                                (!rsc.is_empty()).then_some(rsc);
                                            t.remote_script_args_override = rargs;
                                            t.post_deploy_health_url =
                                                (!rh.is_empty()).then_some(rh);
                                        }
                                        v.persist_cicd_config("已保存单仓 CI/CD 配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开环境配置弹窗（支持修改发布脚本、外部 `.conf` 0600 同步以及服务器 SSH/CD 配置）。
    pub(in crate::preview) fn edit_cicd_env(&self, w: &mut Window, cx: &mut Context<Self>) {
        let idx = self.ops.as_ref().map(|o| o.cicd.active_env).unwrap_or(0);
        self.edit_cicd_env_at(idx, w, cx);
    }

    /// 打开指定索引环境的配置弹窗。
    pub(in crate::preview) fn edit_cicd_env_at(
        &self,
        idx: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(env) = self
            .ops
            .as_ref()
            .and_then(|o| o.cicd.config.environments.get(idx).cloned())
        else {
            return;
        };
        let preview_opt = resolve_env_server_preview(&env);
        let srv = preview_opt
            .as_ref()
            .map(|p| p.server.clone())
            .or_else(|| env.server.clone())
            .unwrap_or_default();
        let initial_status = match &preview_opt {
            Some(pv) if pv.from_conf_fallback => format!(
                "已从 .conf 自动预填非密信息（{} · {} · {}）。点「保存环境」即可启用原生 SSH/SCP CD，密码留空保留原密码。",
                if pv.conf_is_0600 { "权限 0600" } else { "权限非 0600" },
                if pv.has_ssh_password { "SSH 密码已配" } else { "SSH 密码未配" },
                if pv.has_sudo_password { "sudo 密码已配" } else { "sudo 密码未配" }
            ),
            Some(pv) if pv.conf_exists => format!(
                "当前已绑定原生 SSH/SCP（{} · {} · {}）。",
                if pv.conf_is_0600 { "权限 0600" } else { "权限非 0600" },
                if pv.has_ssh_password { "SSH 密码已配" } else { "SSH 密码未配" },
                if pv.has_sudo_password { "sudo 密码已配" } else { "sudo 密码未配" }
            ),
            _ => "未填写服务器 Host 时将使用下方本地发布脚本；可选择外部 0600 .conf 后点「从 .conf 载入」。".into(),
        };
        let status_msg = std::rc::Rc::new(std::cell::RefCell::new(initial_status));
        let prefix_default = normalize_conf_prefix(&srv.conf_prefix, &env.id);

        let name_in = cx.new(|cx| InputState::new(w, cx).default_value(env.name.clone()));
        let cfg_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.config_path.clone().unwrap_or_default())
                .placeholder("外部 0600 .conf 绝对路径（保存时同步非密与新密码）")
        });
        let prefix_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(prefix_default)
                .placeholder("如 TEST 或 PROD")
        });
        let script_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_script.clone().unwrap_or_default())
                .placeholder("可选本地发布脚本路径（未配置服务器 SSH 时使用）")
        });
        let args_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(env.deploy_args.join(" "))
                .placeholder("{env} {target} {artifact} {dry_run_flag}")
        });

        let host_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.host.clone())
                .placeholder("留空则不启用原生 SSH/SCP 发布")
        });
        let port_in = cx.new(|cx| InputState::new(w, cx).default_value(srv.port.to_string()));
        let user_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.user.clone())
                .placeholder("如 deploy")
        });
        let key_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.ssh_key_path.clone().unwrap_or_default())
                .placeholder("留空沿用系统默认私钥或 SSH Agent")
        });
        let ssh_pw_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("留空保持外部 0600 文件原密码（不写入 json）")
        });
        let sudo_pw_in = cx.new(|cx| {
            InputState::new(w, cx).placeholder("留空保持外部 0600 文件原密码（不写入 json）")
        });
        let upload_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_upload_dir.clone())
                .placeholder("/tmp")
        });
        let app_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_app_dir.clone())
                .placeholder("如 /opt/app")
        });
        let rscript_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_script.clone())
                .placeholder("如 /opt/app/deploy.sh")
        });
        let rargs_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.remote_script_args.join(" "))
                .placeholder("如 deploy {target} {remote_artifact}")
        });
        let health_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(srv.health_check_url.clone().unwrap_or_default())
                .placeholder("可选 http(s)://... 健康探针")
        });

        let is_prod = std::rc::Rc::new(std::cell::Cell::new(env.production));
        let req_600 = std::rc::Rc::new(std::cell::Cell::new(env.require_0600));
        let use_pw = std::rc::Rc::new(std::cell::Cell::new(srv.auth_mode == SshAuthMode::Password));
        let use_sudo = std::rc::Rc::new(std::cell::Cell::new(srv.use_sudo));
        let keep_uploaded = std::rc::Rc::new(std::cell::Cell::new(srv.keep_uploaded_artifact));
        let existing_ops = srv.remote_ops.clone();
        let existing_preflight = srv.preflight_cmd.clone();
        let existing_timeout = srv.health_timeout_secs;
        let env_id_str = env.id.clone();

        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, prod_s, mode_s, pw_mode_s, sudo_s, keep_s, st_rc) = (
                owner.clone(),
                is_prod.clone(),
                req_600.clone(),
                use_pw.clone(),
                use_sudo.clone(),
                keep_uploaded.clone(),
                status_msg.clone(),
            );
            let (o_sw1, o_sw2, o_sw3, o_sw4, o_sw5) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (o_pk_conf, o_pk_key, o_pk_ls, o_view_ls) = (
                owner.clone(),
                owner.clone(),
                owner.clone(),
                owner.clone(),
            );
            let (pk_conf_in, pk_key_in, pk_ls_in, view_ls_in) = (
                cfg_in.clone(),
                key_in.clone(),
                script_in.clone(),
                script_in.clone(),
            );
            let st_load = st_rc.clone();
            let (n, c, pf, s, a) = (
                name_in.clone(),
                cfg_in.clone(),
                prefix_in.clone(),
                script_in.clone(),
                args_in.clone(),
            );
            let (hi, pi, ui, ki, spw, sdpw, udi, adi, rsi, rai, hli) = (
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                ssh_pw_in.clone(),
                sudo_pw_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let p_c = prod_s.clone();
            let m_c = mode_s.clone();
            let pm_c = pw_mode_s.clone();
            let sd_c = sudo_s.clone();
            let kp_c = keep_s.clone();

            let load_owner = owner.clone();
            let test_owner = owner.clone();
            let (t_hi, t_pi, t_ui, t_ki, t_cfg, t_pfx, t_udi, t_adi, t_rsi, t_rai, t_hli) = (
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                cfg_in.clone(),
                prefix_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let (t_spw, t_sdpw, t_pm, t_sd, t_kp, t_r600) = (
                ssh_pw_in.clone(),
                sudo_pw_in.clone(),
                pw_mode_s.clone(),
                sudo_s.clone(),
                keep_s.clone(),
                mode_s.clone(),
            );
            let st_test = st_rc.clone();
            let env_id_for_test = env_id_str.clone();
            let ops_for_test = existing_ops.clone();
            let preflight_for_test = existing_preflight.clone();
            let (lc, lpf, lhi, lpi, lui, lki, ludi, ladi, lrsi, lrai, lhli) = (
                cfg_in.clone(),
                prefix_in.clone(),
                host_in.clone(),
                port_in.clone(),
                user_in.clone(),
                key_in.clone(),
                upload_dir_in.clone(),
                app_dir_in.clone(),
                rscript_in.clone(),
                rargs_in.clone(),
                health_in.clone(),
            );
            let (l_pm, l_sd, l_kp) = (pw_mode_s.clone(), sudo_s.clone(), keep_s.clone());
            let env_id_for_load = env_id_str.clone();
            let env_id_for_save = env_id_str.clone();
            let ops_for_save = existing_ops.clone();
            let preflight_for_save = existing_preflight.clone();

            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(Input::new(input).small())
            };
            let cur_status_text = st_rc.borrow().clone();
            let t_dlg = cx.theme();
            let card_bg = t_dlg.muted.opacity(0.22);
            let card_border = t_dlg.border.opacity(0.75);
            let card_hdr = |icon_name: &'static str, title: &'static str, sub: &'static str| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .pb_1p5()
                    .border_b_1()
                    .border_color(card_border)
                    .child(shell::icon(icon_name).size(px(13.)).text_color(t_dlg.primary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t_dlg.muted_foreground)
                            .child(sub),
                    )
            };
            dialog
                .title(format!("环境与服务器 CD 配置 · {}", env.id))
                .description("密码仅同步至外部 0600 .conf，绝不写入 cicd-config.json 或回填到界面。")
                .width(px(720.))
                .child(
                    v_flex()
                        .id("cicd-env-form")
                        .w_full()
                        .max_h(px(540.))
                        .overflow_y_scroll()
                        .pr_2()
                        .pb_3()
                        .gap_3()
                        .child(
                            div()
                                .w_full()
                                .px_3()
                                .py_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(card_border)
                                .bg(t_dlg.muted.opacity(0.42))
                                .text_xs()
                                .text_color(t_dlg.foreground)
                                .whitespace_normal()
                                .child(cur_status_text),
                        )
                        // 卡片 1：环境与权限
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr("shield-check", "环境与权限", "标识与外部凭据文件"))
                                .child(field("环境名称", &name_in))
                                .child(
                                    h_flex()
                                        .gap_5()
                                        .items_center()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-prod")
                                                        .checked(prod_s.get())
                                                        .on_click(move |checked, _, cx| {
                                                            p_c.set(*checked);
                                                            let _ = o_sw1
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("正式环境（强警告）")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-600")
                                                        .checked(req_s_val(&mode_s))
                                                        .on_click(move |checked, _, cx| {
                                                            m_c.set(*checked);
                                                            let _ = o_sw2
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("校验 0600 权限")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("外部 .conf 文件路径", &cfg_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-conf")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_conf_in.clone();
                                                    let _ = o_pk_conf.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择外部 .conf 配置文件",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .child(div().w(px(90.)).child(field("变量前缀", &prefix_in)))
                                        .child(
                                            Button::new("cicd-env-load-conf")
                                                .small()
                                                .outline()
                                                .label("从 .conf 载入")
                                                .on_click(move |_, w, cx| {
                                                    let path_s =
                                                        lc.read(cx).value().trim().to_owned();
                                                    let pfx = normalize_conf_prefix(
                                                        lpf.read(cx).value().trim(),
                                                        &env_id_for_load,
                                                    );
                                                    match load_env_from_conf(
                                                        Path::new(&path_s),
                                                        &pfx,
                                                        false,
                                                    ) {
                                                        Ok((loaded, creds)) => {
                                                            lhi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.host.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lpi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.port.to_string(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lui.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.user.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lki.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .ssh_key_path
                                                                        .clone()
                                                                        .unwrap_or_default(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            ludi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .remote_upload_dir
                                                                        .clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            ladi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.remote_app_dir.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lrsi.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded.remote_script.clone(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lrai.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .remote_script_args
                                                                        .join(" "),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            lhli.update(cx, |s, cx| {
                                                                s.set_value(
                                                                    loaded
                                                                        .health_check_url
                                                                        .clone()
                                                                        .unwrap_or_default(),
                                                                    w,
                                                                    cx,
                                                                )
                                                            });
                                                            l_pm.set(
                                                                loaded.auth_mode
                                                                    == SshAuthMode::Password,
                                                            );
                                                            l_sd.set(loaded.use_sudo);
                                                            l_kp.set(loaded.keep_uploaded_artifact);
                                                            *st_load.borrow_mut() = format!(
                                                                "已载入 {}@{}:{}（{} · {}），密码未回填，留空可保留原密码。",
                                                                loaded.user,
                                                                loaded.host,
                                                                loaded.port,
                                                                if creds.ssh_password.is_some() {
                                                                    "SSH 密码已配"
                                                                } else {
                                                                    "SSH 密码未配"
                                                                },
                                                                if creds.sudo_password.is_some() {
                                                                    "sudo 密码已配"
                                                                } else {
                                                                    "sudo 密码未配"
                                                                }
                                                            );
                                                            let _ = load_owner.update(cx, |v, cx| {
                                                                v.error = None;
                                                                cx.notify();
                                                            });
                                                        }
                                                        Err(e) => {
                                                            *st_load.borrow_mut() =
                                                                format!("读取 .conf 失败 · {e}");
                                                            let _ = load_owner.update(cx, |v, cx| {
                                                                v.error = Some(format!(
                                                                    "读取 .conf 失败 · {e}"
                                                                ));
                                                                cx.notify();
                                                            });
                                                        }
                                                    }
                                                }),
                                        ),
                                ),
                        )
                        // 卡片 2：SSH 连接与认证
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr(
                                    "server",
                                    "SSH 连接与认证",
                                    "填写 Host 启用原生并发上传与部署",
                                ))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器 Host / IP", &host_in)),
                                        )
                                        .child(div().w(px(90.)).child(field("端口", &port_in)))
                                        .child(div().w(px(140.)).child(field("用户名", &user_in))),
                                )
                                .child(
                                    h_flex()
                                        .gap_4()
                                        .items_center()
                                        .flex_wrap()
                                        .child(
                                            shell::segmented_wrap(cx)
                                                .child(
                                                    shell::segmented_item(
                                                        "cicd-env-auth-key",
                                                        !req_s_val(&pw_mode_s),
                                                        cx,
                                                    )
                                                    .child("SSH 密钥")
                                                    .on_click({
                                                        let pm = pm_c.clone();
                                                        let o = o_sw3.clone();
                                                        move |_, _, cx| {
                                                            pm.set(false);
                                                            let _ = o.update(cx, |_, cx| {
                                                                cx.notify()
                                                            });
                                                        }
                                                    }),
                                                )
                                                .child(
                                                    shell::segmented_item(
                                                        "cicd-env-auth-pw",
                                                        req_s_val(&pw_mode_s),
                                                        cx,
                                                    )
                                                    .child("SSH 密码")
                                                    .on_click(move |_, _, cx| {
                                                        pm_c.set(true);
                                                        let _ =
                                                            o_sw3.update(cx, |_, cx| cx.notify());
                                                    }),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-sudo")
                                                        .checked(req_s_val(&sudo_s))
                                                        .on_click(move |checked, _, cx| {
                                                            sd_c.set(*checked);
                                                            let _ = o_sw4
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("远端使用 sudo")),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(
                                                    Switch::new("cicd-env-keep-up")
                                                        .checked(req_s_val(&keep_s))
                                                        .on_click(move |checked, _, cx| {
                                                            kp_c.set(*checked);
                                                            let _ = o_sw5
                                                                .update(cx, |_, cx| cx.notify());
                                                        }),
                                                )
                                                .child(div().text_xs().child("成功后保留暂存")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("SSH 私钥路径（密钥模式可选）", &key_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-key")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_key_in.clone();
                                                    let _ = o_pk_key.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择 SSH 私钥文件",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("SSH 密码（仅同步至 .conf）", &ssh_pw_in)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("sudo 密码（仅同步至 .conf）", &sudo_pw_in)),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .justify_end()
                                        .child(
                                            Button::new("cicd-env-test-conn")
                                                .xsmall()
                                                .outline()
                                                .icon(shell::icon("activity").size(px(12.)))
                                                .label("测试连接")
                                                .on_click(move |_, _, cx| {
                                                    let host =
                                                        t_hi.read(cx).value().trim().to_owned();
                                                    let port = t_pi
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .parse::<u16>()
                                                        .ok()
                                                        .filter(|&v| v > 0)
                                                        .unwrap_or(22);
                                                    let user =
                                                        t_ui.read(cx).value().trim().to_owned();
                                                    let kp =
                                                        t_ki.read(cx).value().trim().to_owned();
                                                    let cfg_p =
                                                        t_cfg.read(cx).value().trim().to_owned();
                                                    let pfx = normalize_conf_prefix(
                                                        t_pfx.read(cx).value().trim(),
                                                        &env_id_for_test,
                                                    );
                                                    let srv_cfg = ServerSshConfig {
                                                        host,
                                                        port,
                                                        user,
                                                        auth_mode: if t_pm.get() {
                                                            SshAuthMode::Password
                                                        } else {
                                                            SshAuthMode::Key
                                                        },
                                                        ssh_key_path: (!kp.is_empty()).then_some(kp),
                                                        use_sudo: t_sd.get(),
                                                        conf_prefix: pfx.clone(),
                                                        remote_app_dir: t_adi
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .to_owned(),
                                                        remote_upload_dir: {
                                                            let u = t_udi
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            if u.is_empty() {
                                                                "/tmp".into()
                                                            } else {
                                                                u
                                                            }
                                                        },
                                                        keep_uploaded_artifact: t_kp.get(),
                                                        remote_script: t_rsi
                                                            .read(cx)
                                                            .value()
                                                            .trim()
                                                            .to_owned(),
                                                        remote_script_args: split_argv(
                                                            &t_rai.read(cx).value(),
                                                        ),
                                                        preflight_cmd: preflight_for_test.clone(),
                                                        health_check_url: {
                                                            let u = t_hli
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_owned();
                                                            (!u.is_empty()).then_some(u)
                                                        },
                                                        health_timeout_secs: existing_timeout,
                                                        remote_ops: ops_for_test.clone(),
                                                    };
                                                    if let Err(e) =
                                                        validate_server_ssh_config(&srv_cfg)
                                                    {
                                                        *st_test.borrow_mut() =
                                                            format!("配置校验未通过 · {e}");
                                                        let _ = test_owner
                                                            .update(cx, |_, cx| cx.notify());
                                                        return;
                                                    }
                                                    let mut creds = EnvServerCredentials::default();
                                                    if !cfg_p.is_empty()
                                                        && let Ok((_, loaded)) = load_env_from_conf(
                                                            Path::new(&cfg_p),
                                                            &pfx,
                                                            t_r600.get(),
                                                        )
                                                    {
                                                        creds = loaded;
                                                    }
                                                    let typed_ssh =
                                                        t_spw.read(cx).value().to_string();
                                                    let typed_sudo =
                                                        t_sdpw.read(cx).value().to_string();
                                                    if !typed_ssh.is_empty() {
                                                        creds.ssh_password = Some(typed_ssh);
                                                    }
                                                    if !typed_sudo.is_empty() {
                                                        creds.sudo_password = Some(typed_sudo);
                                                    }
                                                    *st_test.borrow_mut() = format!(
                                                        "正在探测 {}@{}:{} …",
                                                        srv_cfg.user, srv_cfg.host, srv_cfg.port
                                                    );
                                                    let _ = test_owner
                                                        .update(cx, |_, cx| cx.notify());
                                                    let (tx, rx) =
                                                        std::sync::mpsc::channel::<io::Result<(i32, Vec<String>)>>();
                                                    std::thread::spawn(move || {
                                                        let scrubber =
                                                            gitspace_workspace::SecretScrubber::from_credentials(&creds);
                                                        let cancel = Arc::new(AtomicBool::new(false));
                                                        let res = gitspace_workspace::execute_remote_op(
                                                            &srv_cfg,
                                                            &creds,
                                                            &CdToolOverrides::default(),
                                                            &scrubber,
                                                            RemoteOpKind::Status,
                                                            &cancel,
                                                        );
                                                        let _ = tx.send(res);
                                                    });
                                                    let st_done = st_test.clone();
                                                    let o_done = test_owner.clone();
                                                    cx.spawn(async move |cx| {
                                                        loop {
                                                            cx.background_executor()
                                                                .timer(Duration::from_millis(120))
                                                                .await;
                                                            if let Ok(res) = rx.try_recv() {
                                                                cx.update(|cx| {
                                                                    *st_done.borrow_mut() = match res {
                                                                        Ok((0, lines)) => format!(
                                                                            "连接与状态探测成功（返回 {} 行）",
                                                                            lines.len()
                                                                        ),
                                                                        Ok((code, lines)) => {
                                                                            let cleaned: Vec<String> = lines
                                                                                .into_iter()
                                                                                .map(|s| {
                                                                                    gitspace_domain::strip_ansi_and_control(&s)
                                                                                        .trim_end()
                                                                                        .to_owned()
                                                                                })
                                                                                .filter(|s| !s.trim().is_empty())
                                                                                .collect();
                                                                            if cleaned.is_empty() {
                                                                                format!(
                                                                                    "已连通但命令退出码 {code}（无附加输出）"
                                                                                )
                                                                            } else if cleaned.len() == 1 {
                                                                                format!(
                                                                                    "已连通但命令退出码 {code} · {}",
                                                                                    cleaned[0]
                                                                                )
                                                                            } else {
                                                                                format!(
                                                                                    "已连通但命令退出码 {code}：\n{}",
                                                                                    cleaned.join("\n")
                                                                                )
                                                                            }
                                                                        }
                                                                        Err(e) => format!(
                                                                            "连接测试失败 · {e}"
                                                                        ),
                                                                    };
                                                                    let _ = o_done.update(
                                                                        cx,
                                                                        |_, cx| cx.notify(),
                                                                    );
                                                                });
                                                                break;
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                                }),
                                        ),
                                ),
                        )
                        // 卡片 3：目录、脚本与健康探针
                        .child(
                            v_flex()
                                .w_full()
                                .p_3()
                                .gap_2p5()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(card_border)
                                .bg(card_bg)
                                .child(card_hdr(
                                    "folder-git-2",
                                    "目录、脚本与运维模板",
                                    "远端路径与本地回退脚本",
                                ))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器上传暂存目录", &upload_dir_in)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("服务器应用目录（可选）", &app_dir_in)),
                                        ),
                                )
                                .child(field("服务器部署脚本路径（绝对路径）", &rscript_in))
                                .child(field("服务器部署脚本参数模板", &rargs_in))
                                .child(field("部署后 HTTP 健康检查 URL（可选）", &health_in))
                                .child(
                                    div()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(card_border)
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t_dlg.muted_foreground)
                                        .child("本地发布脚本回退（未填写服务器 Host 时生效）"),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_end()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(field("默认本地发布脚本路径", &script_in)),
                                        )
                                        .child(
                                            Button::new("cicd-env-pick-ls")
                                                .small()
                                                .outline()
                                                .label("选取…")
                                                .on_click(move |_, w, cx| {
                                                    let inp = pk_ls_in.clone();
                                                    let _ = o_pk_ls.update(cx, |v, cx| {
                                                        v.pick_path_into_input(
                                                            inp,
                                                            true,
                                                            false,
                                                            "选择本地发布脚本",
                                                            None,
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("cicd-env-view-ls")
                                                .small()
                                                .outline()
                                                .label("查看")
                                                .on_click(move |_, w, cx| {
                                                    let raw = view_ls_in
                                                        .read(cx)
                                                        .value()
                                                        .trim()
                                                        .to_owned();
                                                    if raw.is_empty() {
                                                        return;
                                                    }
                                                    let _ = o_view_ls.update(cx, |v, cx| {
                                                        v.open_bash_script_editor(
                                                            PathBuf::from(raw),
                                                            w,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        ),
                                )
                                .child(field("默认本地参数模板", &args_in)),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-env-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-env-save")
                                .small()
                                .primary()
                                .label("保存环境")
                                .on_click(move |_, w, cx| {
                                    let name = n.read(cx).value().trim().to_owned();
                                    let cfg_p = c.read(cx).value().trim().to_owned();
                                    let pfx = normalize_conf_prefix(
                                        pf.read(cx).value().trim(),
                                        &env_id_for_save,
                                    );
                                    let script = s.read(cx).value().trim().to_owned();
                                    let args = split_argv(&a.read(cx).value());
                                    let prod = prod_s.get();
                                    let r600 = mode_s.get();

                                    let host = hi.read(cx).value().trim().to_owned();
                                    let port = pi
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<u16>()
                                        .ok()
                                        .filter(|&v| v > 0)
                                        .unwrap_or(22);
                                    let user = ui.read(cx).value().trim().to_owned();
                                    let kp = ki.read(cx).value().trim().to_owned();
                                    let ssh_pw = spw.read(cx).value().to_string();
                                    let sudo_pw = sdpw.read(cx).value().to_string();
                                    let upload_dir = udi.read(cx).value().trim().to_owned();
                                    let app_dir = adi.read(cx).value().trim().to_owned();
                                    let rscript = rsi.read(cx).value().trim().to_owned();
                                    let rargs = split_argv(&rai.read(cx).value());
                                    let health_url = hli.read(cx).value().trim().to_owned();
                                    let auth_mode = if pw_mode_s.get() {
                                        SshAuthMode::Password
                                    } else {
                                        SshAuthMode::Key
                                    };
                                    let use_sudo_val = sudo_s.get();
                                    let keep_val = keep_s.get();

                                    let server_opt = if !host.is_empty() {
                                        let srv_cfg = ServerSshConfig {
                                            host,
                                            port,
                                            user,
                                            auth_mode,
                                            ssh_key_path: (!kp.is_empty()).then_some(kp.clone()),
                                            use_sudo: use_sudo_val,
                                            conf_prefix: pfx.clone(),
                                            remote_app_dir: app_dir,
                                            remote_upload_dir: if upload_dir.is_empty() {
                                                "/tmp".into()
                                            } else {
                                                upload_dir
                                            },
                                            keep_uploaded_artifact: keep_val,
                                            remote_script: rscript,
                                            remote_script_args: rargs,
                                            preflight_cmd: preflight_for_save.clone(),
                                            health_check_url: (!health_url.is_empty())
                                                .then_some(health_url),
                                            health_timeout_secs: existing_timeout,
                                            remote_ops: ops_for_save.clone(),
                                        };
                                        if let Err(e) = validate_server_ssh_config(&srv_cfg) {
                                            let _ = owner.update(cx, |v, cx| {
                                                v.error =
                                                    Some(format!("服务器配置校验失败 · {e}"));
                                                cx.notify();
                                            });
                                            return;
                                        }
                                        if !cfg_p.is_empty() {
                                            let creds = EnvServerCredentials {
                                                ssh_password: (!ssh_pw.is_empty())
                                                    .then_some(ssh_pw),
                                                sudo_password: (!sudo_pw.is_empty())
                                                    .then_some(sudo_pw),
                                                ssh_key_path: (!kp.is_empty()).then_some(kp),
                                            };
                                            if let Err(e) = sync_env_to_conf(
                                                Path::new(&cfg_p),
                                                &pfx,
                                                &srv_cfg,
                                                &creds,
                                                true,
                                            ) {
                                                let _ = owner.update(cx, |v, cx| {
                                                    v.error = Some(format!(
                                                        "同步外部 0600 .conf 失败 · {e}"
                                                    ));
                                                    cx.notify();
                                                });
                                                return;
                                            }
                                        }
                                        Some(srv_cfg)
                                    } else {
                                        None
                                    };

                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops
                                            && let Some(e) = ops.cicd.config.environments.get_mut(idx)
                                        {
                                            if !name.is_empty() {
                                                e.name = name;
                                            }
                                            e.production = prod;
                                            e.require_0600 = r600;
                                            e.config_path = (!cfg_p.is_empty()).then_some(cfg_p);
                                            e.deploy_script = (!script.is_empty()).then_some(script);
                                            e.deploy_args = args;
                                            e.server = server_opt;
                                        }
                                        v.persist_cicd_config("已保存环境与服务器 CD 配置", cx);
                                    });
                                }),
                        ),
                )
        });
    }

    /// 打开本机构建资源预算与日志/产物/部署仓库目录弹窗。
    pub(in crate::preview) fn edit_cicd_resources(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((res, log_dir, artifact_dir, repos_root, fail_fast_init, dirty_init)) =
            self.ops.as_ref().map(|o| {
                (
                    o.cicd.config.resources.clone(),
                    o.cicd.config.log_dir.clone(),
                    o.cicd.config.artifact_dir.clone(),
                    o.cicd.config.deploy_repos_root.clone(),
                    o.cicd.config.fail_fast,
                    o.cicd.config.dirty_branch_policy,
                )
            })
        else {
            return;
        };
        let jobs_in = cx.new(|cx| InputState::new(w, cx).default_value(res.build_jobs.to_string()));
        let upload_jobs_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.upload_jobs.to_string()));
        let workers_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.build_workers.to_string()));
        let node_in =
            cx.new(|cx| InputState::new(w, cx).default_value(res.node_heap_mb.to_string()));
        let jvm_in = cx.new(|cx| InputState::new(w, cx).default_value(res.jvm_heap_mb.to_string()));
        let log_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(log_dir.unwrap_or_default())
                .placeholder("留空使用工作区默认日志目录（cicd-logs）")
        });
        let art_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(artifact_dir.unwrap_or_default())
                .placeholder("留空使用工作区默认产物目录（cicd-artifacts）")
        });
        let repos_dir_in = cx.new(|cx| {
            InputState::new(w, cx)
                .default_value(repos_root.unwrap_or_default())
                .placeholder("可选独立部署仓库根目录（如 deploy/repos）")
        });
        let bg_nice = std::rc::Rc::new(std::cell::Cell::new(res.background_nice));
        let fail_fast_state = std::rc::Rc::new(std::cell::Cell::new(fail_fast_init));
        let dirty_state = std::rc::Rc::new(std::cell::Cell::new(dirty_init));
        let owner = cx.weak_entity();
        w.open_alert_dialog(cx, move |dialog, _, cx| {
            let (owner, bg_s, ff_s, dr_s) = (
                owner.clone(),
                bg_nice.clone(),
                fail_fast_state.clone(),
                dirty_state.clone(),
            );
            let (o_pk1, o_pk2, o_pk3) = (owner.clone(), owner.clone(), owner.clone());
            let (od1, od2, od3) = (owner.clone(), owner.clone(), owner.clone());
            let (dr_c1, dr_c2, dr_c3) = (dr_s.clone(), dr_s.clone(), dr_s.clone());
            let ff_c = ff_s.clone();
            let dirty_cur = dr_s.get();
            let (jb, ujb, wk, nd, jv, ld, ad, rd) = (
                jobs_in.clone(),
                upload_jobs_in.clone(),
                workers_in.clone(),
                node_in.clone(),
                jvm_in.clone(),
                log_dir_in.clone(),
                art_dir_in.clone(),
                repos_dir_in.clone(),
            );
            let (pk_ld, pk_ad, pk_rd) =
                (log_dir_in.clone(), art_dir_in.clone(), repos_dir_in.clone());
            let b_c = bg_s.clone();
            let field = |label: &'static str, input: &Entity<InputState>| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(label),
                    )
                    .child(Input::new(input).small())
            };
            dialog
                .title("构建资源预算与目录设置")
                .description("控制并发目标数、Node / JVM 堆、后台优先级及日志/产物/部署仓库目录。")
                .width(px(580.))
                .child(
                    v_flex()
                        .w_full()
                        .gap_2p5()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("并行目标数 build_jobs（1–8）", &jobs_in)),
                                )
                                .child(div().flex_1().child(field(
                                    "并行上传数 upload_jobs（1–6）",
                                    &upload_jobs_in,
                                ))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("工具线程数（1–8）", &workers_in)),
                                )
                                .child(div().flex_1().child(field("Node 堆 MiB", &node_in)))
                                .child(div().flex_1().child(field("JVM 堆 MiB", &jvm_in))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field("构建日志目录（可选绝对路径）", &log_dir_in)),
                                )
                                .child(
                                    Button::new("cicd-res-pick-log")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_ld.clone();
                                            let _ = o_pk1.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择构建日志目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(
                                    div().flex_1().child(field(
                                        "构建产物留存目录（可选绝对路径）",
                                        &art_dir_in,
                                    )),
                                )
                                .child(
                                    Button::new("cicd-res-pick-art")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_ad.clone();
                                            let _ = o_pk2.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择构建产物留存目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_end()
                                .child(div().flex_1().child(field(
                                    "独立部署仓库根目录（可选绝对路径）",
                                    &repos_dir_in,
                                )))
                                .child(
                                    Button::new("cicd-res-pick-repos")
                                        .small()
                                        .outline()
                                        .label("选取…")
                                        .on_click(move |_, w, cx| {
                                            let inp = pk_rd.clone();
                                            let _ = o_pk3.update(cx, |v, cx| {
                                                v.pick_path_into_input(
                                                    inp,
                                                    false,
                                                    true,
                                                    "选择独立部署仓库根目录",
                                                    None,
                                                    w,
                                                    cx,
                                                );
                                            });
                                        }),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .pt_1()
                                .items_center()
                                .child(
                                    Switch::new("cicd-res-nice")
                                        .checked(bg_s.get())
                                        .on_click(move |checked, w, _| {
                                            b_c.set(*checked);
                                            w.refresh();
                                        }),
                                )
                                .child(div().text_xs().child("后台低优先级调度（nice -n 10）")),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Switch::new("cicd-res-fail-fast")
                                        .checked(ff_s.get())
                                        .on_click(move |checked, w, _| {
                                            ff_c.set(*checked);
                                            w.refresh();
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .child("原子整体构建（失败即自动中止其余目标）"),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("构建分支未提交变更处理（工作区默认）"),
                                )
                                .child(
                                    shell::segmented_wrap(cx)
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-fail",
                                                dirty_cur == DirtyBranchPolicy::Fail,
                                                cx,
                                            )
                                            .child("直接失败")
                                            .on_click(move |_, w, cx| {
                                                dr_c1.set(DirtyBranchPolicy::Fail);
                                                let _ = od1.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        )
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-discard",
                                                dirty_cur == DirtyBranchPolicy::DiscardAndContinue,
                                                cx,
                                            )
                                            .child("丢弃变更继续")
                                            .on_click(move |_, w, cx| {
                                                dr_c2.set(DirtyBranchPolicy::DiscardAndContinue);
                                                let _ = od2.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        )
                                        .child(
                                            shell::segmented_item(
                                                "cicd-res-dirty-keep",
                                                dirty_cur == DirtyBranchPolicy::KeepAndBuild,
                                                cx,
                                            )
                                            .child("保留按磁盘构建")
                                            .on_click(move |_, w, cx| {
                                                dr_c3.set(DirtyBranchPolicy::KeepAndBuild);
                                                let _ = od3.update(cx, |_, cx| cx.notify());
                                                w.refresh();
                                            }),
                                        ),
                                )
                                .when(dirty_cur == DirtyBranchPolicy::DiscardAndContinue, |col| {
                                    col.child(shell::dialog_notice(
                                        "triangle-alert",
                                        "选择「丢弃变更继续」将在构建前执行 git reset --hard 与 git clean -fd（保留 .gitignore 文件与 .env）。",
                                        shell::Tone::Warning,
                                        cx,
                                    ))
                                }),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cicd-res-cancel")
                                .small()
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cicd-res-save")
                                .small()
                                .primary()
                                .label("应用")
                                .on_click(move |_, w, cx| {
                                    let jobs = jb
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(1)
                                        .clamp(1, 8);
                                    let upload_jobs = ujb
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2)
                                        .clamp(1, 6);
                                    let workers = wk
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2)
                                        .clamp(1, 8);
                                    let node_mb = nd
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(4096)
                                        .clamp(512, 16384);
                                    let jvm_mb = jv
                                        .read(cx)
                                        .value()
                                        .trim()
                                        .parse::<usize>()
                                        .unwrap_or(2048)
                                        .clamp(512, 8192);
                                    let log_dir_val = ld.read(cx).value().trim().to_owned();
                                    let art_dir_val = ad.read(cx).value().trim().to_owned();
                                    let repos_dir_val = rd.read(cx).value().trim().to_owned();
                                    let nice = bg_s.get();
                                    let fail_fast = ff_s.get();
                                    let dirty_pol = dr_s.get();
                                    w.close_dialog(cx);
                                    let _ = owner.update(cx, |v, cx| {
                                        if let Some(ops) = &mut v.ops {
                                            ops.cicd.config.resources = CicdResources {
                                                build_jobs: jobs,
                                                upload_jobs,
                                                build_workers: workers,
                                                node_heap_mb: node_mb,
                                                jvm_heap_mb: jvm_mb,
                                                background_nice: nice,
                                                use_cache: res.use_cache,
                                            };
                                            ops.cicd.config.fail_fast = fail_fast;
                                            ops.cicd.config.dirty_branch_policy = dirty_pol;
                                            ops.cicd.config.log_dir =
                                                (!log_dir_val.is_empty()).then_some(log_dir_val);
                                            ops.cicd.config.artifact_dir =
                                                (!art_dir_val.is_empty()).then_some(art_dir_val);
                                            ops.cicd.config.deploy_repos_root = (!repos_dir_val
                                                .is_empty())
                                            .then_some(repos_dir_val);
                                        }
                                        v.persist_cicd_config("已更新构建资源预算与目录设置", cx);
                                    });
                                }),
                        ),
                )
        });
    }
}
