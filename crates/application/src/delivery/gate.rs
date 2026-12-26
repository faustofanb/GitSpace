//! 每个变更只核准一个仓或一个目标，送验与结案核对所有必选仓。
use super::*;

/// 缺少依据或范围时不替用户生成默认结论。
fn reason(value: &str) -> io::Result<String> {
    if value.trim().is_empty() || value.len() > 4096 || value.contains('\0') {
        return Err(invalid("请填写范围和依据，最多 4 KiB"));
    }
    Ok(value.trim().to_string())
}

/// 同一版本才可继续。其他仓已通过的证据不因单仓修改而丢失。
fn validated(r: &Row) -> io::Result<()> {
    if !r.passed() {
        return Err(invalid(
            "验收未通过或输入已变化，请核对批注与版本，必要时打回复审",
        ));
    }
    Ok(())
}

/// 可达性与重放保护。目标以前核验的对象若被外部移动，整格暂停，其他格独立。
fn target<'a>(row: &'a Row, name: &str) -> io::Result<(&'a Target, &'a Destination)> {
    let stored = row
        .ledger
        .targets
        .get(name)
        .ok_or_else(|| invalid("目标未登记"))?;
    let d = row
        .actual
        .destinations
        .get(name)
        .filter(|d| d.tip.is_some())
        .ok_or_else(|| invalid("目标分支缺失，请先核对起点"))?;
    if d.occupied {
        return Err(invalid("目标由其他检出占用"));
    }
    Ok((stored, d))
}

/// 所有来源已逐笔归属，不能把合并历史、未归类提交或测试带入业务集合。
fn classified(r: &Row) -> io::Result<()> {
    if r.changes.iter().any(|c| c.side == Side::Index) {
        return Err(invalid("还有索引内容未分轨提交"));
    }
    if r.actual
        .sources
        .iter()
        .any(|p| r.ledger.source(&p.oid).is_none())
        || r.ledger
            .sources
            .iter()
            .any(|s| !r.actual.sources.iter().any(|p| p.oid == s.oid))
    {
        return Err(invalid("存在未对账或已被改写的提交，禁止交付"));
    }
    Ok(())
}

/// 每个必选格内所有来源且仅有一个结论，冲突、未知、漂移与待合入均暂停。
fn finished(row: &Row) -> io::Result<()> {
    validated(row)?;
    classified(row)?;
    let missing = row.validation.missing(&row.rules, true);
    if !missing.is_empty() {
        return Err(invalid(format!(
            "远端交付依据不足 · {}",
            missing.join("、")
        )));
    }
    if row.ledger.targets.is_empty() && row.ledger.local_only.is_none() {
        return Err(invalid("请添加交付目标或明确仅本地交付的依据"));
    }
    for (name, t) in &row.ledger.targets {
        let (_, d) = target(row, name)?;
        if t.conflict.is_some()
            || d.operation.is_some()
            || !d.changes.is_empty()
            || row.actual.sources.iter().any(|s| {
                !matches!(row.status(name, &s.oid), Status::Applied | Status::Excluded)
                    || row.status(name, &s.oid) == Status::Excluded && d.contains.contains(&s.oid)
            })
        {
            return Err(invalid(format!(
                "目标 {name} 尚有未核实、冲突或原本已包含的排除项"
            )));
        }
    }
    Ok(())
}

/// 后续操作的状态必须确认到此刻的分支和优选索引。
fn conflict<'a>(row: &'a Row, name: &str) -> io::Result<(&'a Conflict, &'a Destination)> {
    let (t, d) = target(row, name)?;
    let c = t
        .conflict
        .as_ref()
        .ok_or_else(|| invalid("缺少本应用的拣选冲突收据"))?;
    if d.picking.as_ref() != Some(&c.source)
        || d.tip.as_ref() != Some(&c.before)
        || !d.mounted
        || d.foreign
        || d.changes.iter().any(|f| !c.paths.contains(&f.path))
    {
        return Err(invalid("拣选操作或冲突内容归属不明，保留现场"));
    }
    Ok((c, d))
}

/// 仅已确认的提交轨道可改变索引或调用钩子。
fn permission(r: &Row, action: GitAction) -> io::Result<()> {
    if !r.rules.git.iter().any(|s| s == action.key()) {
        return Err(invalid("当前项目策略禁止此 Git 动作"));
    }
    Ok(())
}

impl Plan {
    /// 从实际工作树、上次收据和用户输入构造可审批计划。
    pub(super) fn build(
        port: &impl DeliveryPort,
        page: Arc<Page>,
        mut board: Board,
        repo: &str,
        event: Event,
        id: Uuid,
        now: SystemTime,
    ) -> io::Result<Self> {
        let row = board
            .rows
            .get_mut(repo)
            .ok_or_else(|| invalid("交付仓不属于此需求"))?;
        if row.ledger.finish.is_some() {
            return Err(invalid("该仓已清理或确认保留，不能重放"));
        }
        if let Event::Target(name, base) = &event {
            if !branch_name(name) || name == &row.tree.branch {
                return Err(invalid("请填写有效的独立目标短名"));
            }
            let info = port.observe(&row.tree, &[name.clone()].into(), false)?;
            let dest = info
                .destinations
                .get(name)
                .ok_or_else(|| invalid("目标状态未知"))?
                .clone();
            if let Some(oid) = base {
                permission(row, GitAction::NewBranch)?;
                if dest.tip.is_some() || !port.clean_base(&row.task, oid, &row.tree)? {
                    return Err(invalid("目标重名或起点并非任务基线及其祖先"));
                }
            } else if dest.tip.is_none() || row.ledger.targets.contains_key(name) {
                return Err(invalid("目标缺失或已经登记"));
            }
            row.actual.destinations.insert(name.clone(), dest);
        }
        let mut state = board.state.clone();
        let project = page
            .document
            .project
            .as_ref()
            .ok_or_else(|| invalid("立项记录缺失"))?;
        let mut flow = project.delivery.clone().unwrap_or_default();
        flow.operation = id;
        flow.repos = board
            .rows
            .iter()
            .map(|(key, r)| (key.clone(), r.ledger.clone()))
            .collect();
        let mut command = None;
        let timestamp = now
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let r = &board.rows[repo];
        let ledger = flow
            .repos
            .get_mut(repo)
            .ok_or_else(|| invalid("缺少交付台账"))?;
        let mut detail = String::new();
        match (&*state, &event) {
            ("new", Event::Start) => state = "active".into(),
            ("active", Event::Submit) => {
                for (key, row) in &board.rows {
                    if let Some(first) = row.blockers.first() {
                        return Err(invalid(format!("{key} · {first}")));
                    }
                    if row
                        .changes
                        .iter()
                        .any(|c| row.rules.track(&c.path).is_none())
                    {
                        return Err(invalid(format!("{key} 含须人工分离的私有路径")));
                    }
                    let l = flow
                        .repos
                        .get_mut(key)
                        .ok_or_else(|| invalid("缺少本仓核对记录"))?;
                    if l.attempt.is_none() || row.input != l.input {
                        l.input = row.input.clone();
                        l.attempt = Some(id);
                    }
                }
                state = "review".into();
            }
            ("review", Event::Adopt(key, operation)) => {
                if !r.valid() {
                    return Err(invalid("验收批次已变化"));
                }
                let attempt = ledger.attempt.ok_or_else(|| invalid("缺少送验批次"))?;
                if ledger.evidence.iter().any(|e| {
                    e.execution
                        .as_ref()
                        .is_some_and(|(k, id)| k == key && id == operation)
                }) {
                    return Err(invalid("已使用这份工具收据"));
                }
                let (kind, description) = r.validation.import(key, *operation)?;
                ledger.evidence.push(Evidence {
                    execution: Some((key.clone(), *operation)),
                    kind,
                    attempt,
                    input: ledger.input.clone(),
                    detail: description,
                });
                detail = kind.label();
            }
            ("review", Event::Record(kind, description)) => {
                let attempt = ledger.attempt.ok_or_else(|| invalid("缺少送验批次"))?;
                if *kind == ResultKind::Failed {
                    ledger.attempt = None;
                    state = "active".into()
                } else if !r.valid() {
                    return Err(invalid("验证输入已变，请打回并重新送验"));
                }
                ledger.evidence.push(Evidence {
                    execution: None,
                    kind: *kind,
                    attempt,
                    input: ledger.input.clone(),
                    detail: reason(description)?,
                });
                detail = kind.label();
            }
            ("review", Event::Commit(track, subject, body)) => {
                validated(r)?;
                if !r.rules.commit
                    || r.actual
                        .sources
                        .iter()
                        .any(|s| ledger.source(&s.oid).is_none())
                {
                    return Err(invalid("项目禁止提交或有外部提交未对账"));
                }
                let paths = r.rules.split(&r.changes, *track).map_err(invalid)?;
                let msg = r
                    .rules
                    .message(&board.key.id, *track, subject, body)
                    .map_err(invalid)?;
                if r.rules.classify(&paths, &msg).map_err(invalid)? != *track {
                    return Err(invalid("提交类别不符"));
                }
                command = Some(Command::Commit(*track, msg, paths));
            }
            ("review", Event::Account(oid, track, description)) => {
                validated(r)?;
                let c = r
                    .actual
                    .sources
                    .iter()
                    .find(|s| s.oid == *oid)
                    .ok_or_else(|| invalid("未知提交"))?;
                if ledger.source(oid).is_some() {
                    return Err(invalid("此来源已登记"));
                }
                if *track != Track::Foreign
                    && (c.parent.is_none()
                        || r.rules.classify(&c.paths, &c.message).map_err(invalid)? != *track)
                {
                    return Err(invalid("提交轨道不符，合并或空补丁须人工核对"));
                }
                ledger.sources.push(Source {
                    oid: oid.clone(),
                    track: *track,
                    owned: false,
                    reason: reason(description)?,
                });
                detail = format!("{} {}", track.label(), oid.as_str());
            }
            ("review", Event::Undo(oid)) => {
                validated(r)?;
                permission(r, GitAction::ResetSoft)?;
                let c = r
                    .actual
                    .sources
                    .last()
                    .filter(|s| s.oid == *oid)
                    .ok_or_else(|| invalid("不是本轮末次提交"))?;
                if !ledger.source(oid).is_some_and(|s| s.owned)
                    || r.actual.shared
                    || &r.actual.head != oid
                    || r.changes.iter().any(|c| {
                        c.side
                            != Side::Commit {
                                oid: oid.clone(),
                                parent: Some(r.tree.base.clone()),
                            }
                    })
                    || ledger
                        .targets
                        .values()
                        .any(|t| t.conflict.is_some() || t.results.iter().any(|m| m.source == *oid))
                    || r.actual
                        .destinations
                        .values()
                        .any(|d| d.contains.contains(oid))
                {
                    return Err(invalid("只能撤回本人未共享、未交付、索引干净的末次提交"));
                }
                let parent = c.parent.clone().ok_or_else(|| invalid("不撤回合并提交"))?;
                command = Some(Command::Undo(parent));
                ledger.sources.retain(|c| c.oid != *oid);
                ledger.attempt = None;
                state = "active".into()
            }
            ("review", Event::Target(name, base)) => {
                validated(r)?;
                ledger.local_only = None;
                ledger.targets.entry(name.clone()).or_default();
                detail = name.clone();
                command = base
                    .as_ref()
                    .map(|oid| Command::Create(name.clone(), oid.clone()));
            }
            ("review", Event::Local(text)) if ledger.targets.is_empty() => {
                validated(r)?;
                classified(r)?;
                ledger.local_only = Some(reason(text)?);
            }
            ("review", Event::Pick(name, oid) | Event::Verify(name, oid, _)) => {
                validated(r)?;
                classified(r)?;
                let (t, d) = target(r, name)?;
                let tip = d.tip.clone().ok_or_else(|| invalid("目标分支缺失"))?;
                if !ledger
                    .source(oid)
                    .is_some_and(|s| s.track == Track::Business)
                    || t.conflict.is_some()
                    || d.operation.is_some()
                    || !d.changes.is_empty()
                {
                    return Err(invalid("只交付已确认的业务来源，目标不得有其他操作或修改"));
                }
                let mut excluded = BTreeSet::new();
                for earlier in &r.actual.sources {
                    if earlier.oid == *oid {
                        if earlier.paths.iter().any(|p| excluded.contains(p)) {
                            return Err(invalid("与排除提交有同路径依赖，请人工拆分"));
                        }
                        break;
                    }
                    match r.status(name, &earlier.oid) {
                        Status::Applied => (),
                        Status::Excluded => excluded.extend(earlier.paths.iter().cloned()),
                        _ => return Err(invalid("请先按顺序核对前序来源")),
                    }
                }
                detail = format!("{name} {}", oid.as_str());
                if let Event::Verify(_, _, text) = &event {
                    if !d.exact.contains(oid) {
                        return Err(invalid(
                            "当前目标内容与源对象不一致，可能已回退，禁止直接签收",
                        ));
                    }
                    let t = ledger
                        .targets
                        .get_mut(name)
                        .ok_or_else(|| invalid("目标信息缺失"))?;
                    t.results.retain(|m| m.source != *oid);
                    t.results.push(Mapping {
                        source: oid.clone(),
                        applied: Some(tip.clone()),
                        checked: tip,
                        reason: reason(text)?,
                        at: timestamp,
                    });
                } else {
                    permission(r, GitAction::Pick)?;
                    if !d.mounted
                        || r.status(name, oid) != Status::Pending
                        || d.contains.contains(oid)
                        || d.exact.contains(oid)
                    {
                        return Err(invalid("仅限当前主检出上尚未合入的来源，重复或漂移须复核"));
                    }
                    command = Some(Command::Pick(name.clone(), oid.clone()))
                }
            }

            ("review", Event::Resolve(name, ..) | Event::Continue(name) | Event::Abort(name)) => {
                permission(r, GitAction::Pick)?;
                let (conflict, d) = conflict(r, name)?;
                let id = conflict.source.clone();
                command = Some(match &event {
                    Event::Resolve(_, file, choice)
                        if d.conflicts.iter().any(|c| &c.path == file) =>
                    {
                        Command::Resolve(name.clone(), id, file.clone(), *choice)
                    }
                    Event::Continue(_)
                        if d.conflicts.is_empty()
                            && !d.changes.is_empty()
                            && d.changes.iter().all(|c| c.side == Side::Index) =>
                    {
                        validated(r)?;
                        Command::Continue(name.clone(), id)
                    }
                    Event::Abort(_) => Command::Abort(name.clone(), id),
                    _ => return Err(invalid("路径非本次冲突，或仍有未解决、未暂存的文件")),
                })
            }
            ("review", Event::Finish(remove, text)) => {
                finished(r)?;
                if *remove
                    && (r.actual.ignored
                        || !matches!(r.rules.cleanup.as_str(), "retain_or_remove" | "remove"))
                    || !*remove
                        && !matches!(r.rules.cleanup.as_str(), "retain_or_remove" | "retain")
                {
                    return Err(invalid("清理策略不允许或仍有本地忽略材料，保留任务树"));
                }
                ledger.finish = Some(Finish {
                    removed: *remove,
                    receipt: r.tree.receipt,
                    head: r.actual.head.clone(),
                    branch: r.tree.branch.clone(),
                    reason: reason(text)?,
                });
                if *remove {
                    command = Some(Command::Remove)
                }
                if flow.repos.values().all(|l| l.finish.is_some()) {
                    for row in board.rows.values() {
                        finished(row)?
                    }
                    state = "done".into()
                }
            }
            _ => return Err(invalid("该动作不适用当前阶段，或已有必选目标")),
        }
        flow.log.push(format!(
            "{timestamp} · {repo} · {} · {detail}",
            event.label()
        ));
        let registration = port.catalog().find(board.key.workspace)?.version;
        let digest = Fingerprint::of(&(&board, repo, &event, &command, registration))?;
        let passed = matches!(state.as_str(), "review" | "done")
            && board
                .rows
                .iter()
                .all(|(k, r)| r.valid() && r.validation.accepted(&flow.repos[k], &r.rules));
        let change = Update {
            flow,
            state,
            passed,
            before: page.version.clone(),
            policy: board.policy,
            plan: digest.clone(),
            registration,
            at: now,
        };
        Ok(Self {
            page,
            board,
            repo: repo.into(),
            event,
            command,
            change,
            digest,
            created: now,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验原因字段拦截空白、NUL 与超长输入，合法原因去除首尾空白。
    #[test]
    fn reason_validates_empty_nul_and_size_limit() -> io::Result<()> {
        assert!(reason("").is_err());
        assert!(reason("   \n").is_err());
        assert!(reason("bad\0text").is_err());
        assert!(reason(&"x".repeat(4097)).is_err());
        assert_eq!(reason("  核验通过  ")?, "核验通过");
        Ok(())
    }

    /// 校验策略未授权 Git 动作时 `permission` 必须阻断。
    #[test]
    fn permission_blocks_disallowed_git_action() -> io::Result<()> {
        let ws = gitspace_domain::WorkspaceKey::fresh();
        let common = gitspace_domain::DirectoryIdentity {
            path: PathBuf::from("/tmp/repo/.git"),
            inode: 1,
            created: None,
        };
        let checkout = gitspace_domain::CheckoutIdentity {
            repo: gitspace_domain::RepoKey {
                workspace: ws,
                common: common.clone(),
            },
            git_dir: PathBuf::from("/tmp/repo/.git"),
            relative_path: PathBuf::from("api"),
        };
        let base = Oid::parse(&"1".repeat(40)).ok_or_else(|| invalid("bad synthetic oid"))?;
        let task = Task {
            key: DocKey {
                workspace: ws,
                id: "REQ-1".into(),
            },
            opened: Uuid::nil(),
            round: 1,
            primary: checkout.clone(),
        };
        let rules = Rules {
            required: vec![],
            environment: "local".into(),
            targets: vec![],
            tests: vec![],
            private: vec![],
            test_type: "test".into(),
            test_body: "ok".into(),
            business: "feat: {summary}".into(),
            validation: "both".into(),
            cleanup: "retain".into(),
            commit: true,
            git: vec![],
        };
        let fp = Fingerprint::of(&"stub")?;
        let row = Row {
            validation: Validation {
                checks: BTreeMap::new(),
                history: vec![],
            },
            task: task.clone(),
            tree: Binding {
                owner: Some(task),
                checkout,
                location: common.clone(),
                control: common,
                branch: "task/REQ-1".into(),
                base: base.clone(),
                receipt: Uuid::nil(),
                claimed: false,
            },
            rules,
            review: None,
            approvals: fp.clone(),
            changes: vec![],
            blockers: vec![],
            input: String::new(),
            actual: Observed {
                head: base,
                index: fp.clone(),
                shared: false,
                ignored: false,
                sources: vec![],
                destinations: BTreeMap::new(),
                primary: fp.clone(),
                hooks: [PathBuf::from("/tmp/h1"), PathBuf::from("/tmp/h2")],
                settings: fp,
            },
            ledger: Ledger::default(),
        };
        assert!(permission(&row, GitAction::CommitIndex).is_err());
        assert!(validated(&row).is_err());
        Ok(())
    }
}
