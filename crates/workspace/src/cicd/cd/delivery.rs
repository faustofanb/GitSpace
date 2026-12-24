//! 一次 SSH 交付只生成一段 POSIX sh。命令回执由本次随机标识限定，进度事件无判定权。
use super::*;
use gitspace_domain::cicd::{DeliveryPhase, DeliveryPolicy, DeliveryReceipt, delivery_mode};
use std::{cell::RefCell, time::SystemTime};
use uuid::Uuid;

/// 绑定本次上传的清理权，外部路径不具有清理权。
pub(crate) struct DeliveryOptions<'a> {
    pub policy: &'a DeliveryPolicy,
    pub owner: Option<&'a RemoteStagingGuard>,
    pub connection: &'a str,
    pub artifact_name: Option<&'a str>,
}

/// 将本机接收时刻投影为毫秒时间戳，不依赖远端 GNU date。
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 同一目标的锁名与运行无关，临时文件依靠独占创建、独立尝试号隔离。
pub(super) fn lock_path(dest: &str, parent: &str) -> String {
    let mut hash = gitspace_application::Sha256Hasher::new();
    // 锁位于目标所在目录；别名路径不能通过改变父路径文本绕过同名目标锁。
    hash.update(dest.rsplit('/').next().unwrap_or(dest).as_bytes());
    format!("{parent}/.gitspace-{}.lock", &hash.finalize_hex()[..32])
}

/// 清理必须保存主码，并关闭 errexit 与重复陷阱。各项独立报告失败。
const WRAPPER: &str = r#"
set -e
tmp=''
held=0
phase=prepare
signal=0
report() { printf '\n%s %s %s %s\n' "$token" "$1" "$2" "$3"; }
start() { phase=$1; report start "$phase" "$2"; }
done_phase() { report end "$phase" 0; }
cleanup() {
    resource=$1
    identity=$2
    shift 2
    report start "$resource" "$identity"
    # 合并到同一输出流，避免 stderr 排队使清理诊断误归主流程。
    "$@" 2>&1
    report end "$resource" "$?"
}
finish() {
    rc=$?
    trap - 0
    trap '' HUP INT TERM
    set +e
    report main "$phase" "$rc"
    if [ -n "$tmp" ] && { [ "$rc" -eq 0 ] || [ "$retain" -eq 0 ]; }; then
        cleanup cleanup_target "$actor" @SUDO@rm -f -- "$tmp"
    fi
    if [ "$held" -eq 1 ]; then
        cleanup unlock "$actor" @SUDO@rmdir -- "$lock"
    fi
    if [ "$own" -eq 1 ] && { [ "$rc" -eq 0 ] || [ "$retain" -eq 0 ]; }; then
        if [ -L "$stage" ] || { [ "$phase" = checksum ] && [ "$rc" -ne 0 ]; }; then
            # 已有替换迹象或摘要无法校验，清理权不再可靠。
            report start cleanup_upload ssh
            printf '%s\n' '暂存身份已变化或无法核验，保留现场'
            report end cleanup_upload 75
        else
            cleanup cleanup_upload ssh rm -f -- "$stage"
        fi
    fi
    report receipt "$signal" "$rc"
    exit "$rc"
}
trap finish 0
trap 'signal=1; exit 129' HUP
trap 'signal=1; exit 130' INT
trap 'signal=1; exit 143' TERM
start prepare ssh
if [ -n "$stage" ]; then
    test ! -L "$stage"
    test -f "$stage"
fi
done_phase
if [ -n "$expected" ] && { command -v sha256sum >/dev/null || command -v shasum >/dev/null; }; then
    start checksum ssh
    if command -v sha256sum >/dev/null; then
        actual=$(sha256sum < "$stage")
    else
        actual=$(shasum -a 256 < "$stage")
    fi
    actual=${actual%% *}
    report resource sha256 "$actual"
    test "$actual" = "$expected" || exit 74
    done_phase
fi
"#;

/// 目标临时文件由创建者在同目录创建、复制和移动，成功移动后立即解除登记。
const INSTALL: &str = r#"
start directory "$actor"
# 任一父目录为符号链接时，拒绝在不明位置创建目录、锁或临时文件。
dir=$parent
while [ "$dir" != "/" ]; do
    @SUDO@test ! -L "$dir"
    dir=$(dirname "$dir")
done
@SUDO@mkdir -p -- "$parent"
@SUDO@test ! -L "$parent"
@SUDO@test ! -L "$dest"
@SUDO@test ! -d "$dest"
@SUDO@mkdir -- "$lock"
held=1
done_phase
start copy "$actor"
candidate=$(@SUDO@mktemp "$parent/.gs-$attempt.XXXXXXXXXX")
case "$candidate" in "$parent/.gs-$attempt."??????????) tmp=$candidate ;; *) exit 73 ;; esac
report resource temporary "$tmp"
@SUDO@cp -f -- "$stage" "$tmp"
done_phase
start install "$actor"
@SUDO@mv -f -- "$tmp" "$dest"
tmp=''
done_phase
"#;

/// 对历史上传失败清理只允许本登录身份、生成路径与 SHA-256 同时匹配的文件。
pub(crate) fn retry_upload_cleanup(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    prior: &DeliveryReceipt,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
) -> io::Result<()> {
    validate_server_ssh_config(server)?;
    let file = prior
        .staged
        .as_deref()
        .ok_or_else(|| io::Error::other("缺少暂存路径"))?;
    validate_posix_remote_path(file, "历史暂存")?;
    let root = server.remote_upload_dir.trim_end_matches('/');
    let name = file
        .strip_prefix(&format!("{root}/gitspace-"))
        .ok_or_else(|| io::Error::other("暂存不归本连接"))?;
    let digest = prior
        .artifact_sha256
        .as_deref()
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| io::Error::other("缺少制品摘要"))?;
    if server.keep_uploaded_artifact
        || prior.keep_uploaded
        || !prior.owns_upload
        || prior.destination.as_deref() == Some(file)
        || name.contains('/')
        || !name
            .split(['-', '.'])
            .any(|part| Uuid::parse_str(part).is_ok())
        || !prior.phases.iter().any(|p| {
            p.name == "cleanup_upload" && p.identity == "ssh" && p.code.is_some_and(|n| n != 0)
        })
    {
        return Err(io::Error::other("暂存所有权或清理失败证据不足"));
    }
    let cmd = format!(
        r#"set -e
p={}
test -x {}
test ! -L "$p"
if test -e "$p"; then
 test -f "$p"
 actual=$(sha256sum < "$p")
 test "${{actual%% *}}" = '{}'
 rm -f -- "$p"
fi
test ! -e "$p"
test ! -L "$p""#,
        shell_quote(file),
        shell_quote(if root.is_empty() { "/" } else { root }),
        digest
    );
    let (code, tail) = run_remote_transport_cmd(
        &tools.ssh(),
        &build_ssh_args(server, creds, &cmd),
        server,
        creds,
        tools,
        scrubber,
        None,
        false,
        false,
        cancel,
        None,
        on_line,
    )?;
    if code != 0 {
        return Err(io::Error::other(describe_remote_failure(
            "清理与摘要复核",
            code,
            &tail,
        )));
    }
    Ok(())
}

/// 只解析当前尝试、已知字段的控制帧，普通日志绝不决定退出状态。
fn observe(r: &mut DeliveryReceipt, line: &str, token: &str) -> bool {
    let Some(frame) = line.strip_prefix(token) else {
        if let Some(p) = r.phases.last_mut().filter(|p| {
            p.code.is_none()
                && matches!(
                    p.name.as_str(),
                    "cleanup_target" | "cleanup_upload" | "unlock"
                )
        }) && !line.is_empty()
            && p.detail.is_empty()
        {
            p.detail = gitspace_domain::strip_ansi_and_control(line)
                .chars()
                .take(320)
                .collect();
        }
        if r.policy.progress_events
            && r.progress.len() < 128
            && line.len() < 4096
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
            && v["event"] == "deployment_progress"
        {
            let summary = ["phase", "target", "status", "message"]
                .iter()
                .filter_map(|k| v[*k].as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            r.progress
                .push(gitspace_domain::strip_ansi_and_control(&summary));
        }
        return false;
    };
    let fields: Vec<_> = frame.split_whitespace().collect();
    let [event, name, value] = fields.as_slice() else {
        return true;
    };
    let code = value.parse::<i32>().ok().filter(|n| (0..=255).contains(n));
    match *event {
        "resource"
            if *name == "sha256"
                && value.len() == 64
                && value.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            r.remote_sha256 = Some(value.to_string())
        }
        "resource" if *name == "temporary" => r.temporary = Some(value.to_string()),
        "start" => r.phases.push(DeliveryPhase {
            name: name.to_string(),
            identity: value.to_string(),
            started_ms: now_ms(),
            side_effect: !matches!(*name, "prepare" | "health" | "checksum"),
            ..Default::default()
        }),
        "end" | "main" => {
            if let Some(p) = r
                .phases
                .last_mut()
                .filter(|p| p.name == *name && p.code.is_none())
            {
                p.code = code;
                p.elapsed_ms = now_ms().saturating_sub(p.started_ms);
                if p.name == "install" && code == Some(0) {
                    r.consumed = true;
                }
                if p.name == "script" {
                    r.script_code = code;
                }
                if code != Some(0) {
                    if *event == "main" {
                        r.failed_phase = Some(p.name.clone());
                    } else {
                        p.detail = format!(
                            "{} 清理退出码 {}，残留待核验 · {}",
                            p.identity, value, p.detail
                        );
                        r.warnings.push(format!("{} · {}", p.name, p.detail));
                    }
                }
            }
            if *event == "main" {
                r.reported_main_code = code;
                r.main_code = code;
            }
        }
        "receipt" if *name == "0" && r.main_code == code => r.transport_code = code,
        _ => {}
    }
    true
}

/// 执行并收集主流程、传输与清理证据。失联时只保留已收到的阶段，禁止推测成功。
#[allow(clippy::too_many_arguments)]
pub(crate) fn deliver(
    server: &ServerSshConfig,
    creds: &EnvServerCredentials,
    tools: &CdToolOverrides,
    scrubber: &SecretScrubber,
    env_id: &str,
    target: &str,
    staged: &str,
    destination: Option<&str>,
    script_override: Option<&str>,
    args_override: &[String],
    branch: &str,
    commit: &str,
    log: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    on_line: &dyn Fn(String),
    options: DeliveryOptions<'_>,
) -> io::Result<(DeliveryReceipt, Vec<String>)> {
    validate_server_ssh_config(server)?;
    if !staged.is_empty() {
        validate_posix_remote_path(staged, "远端暂存")?;
    }
    let name = options
        .artifact_name
        .or_else(|| Path::new(staged).file_name()?.to_str())
        .unwrap_or("");
    let dest = destination
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| resolve_remote_dest_path(v, env_id, target, &server.remote_app_dir, name))
        .transpose()?;
    let policy = options.policy;
    let script = script_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| Some(server.remote_script.trim()).filter(|s| !s.is_empty()))
        .filter(|_| !policy.disable_script);
    if let Some(path) = script {
        validate_posix_remote_path(path, "远端部署脚本")?;
    }
    if dest.is_none() && script.is_none() || dest.is_some() && staged.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "交付要求制品及落盘路径或可执行脚本",
        ));
    }
    let attempt = Uuid::new_v4().simple().to_string();
    let token = format!("GS_RECEIPT_{attempt}");
    let actor = if server.use_sudo { "sudo" } else { "ssh" };
    let sp = sudo_prefix(server, creds);
    let mut body = String::new();
    if let Some(d) = &dest {
        if Path::new(d) == Path::new(staged)
            || d.ends_with('/')
            || d.split('/').any(|p| p == ".")
            || d.contains("//")
            || d.rsplit('/').next().is_some_and(|s| s.len() > 255)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "落盘目标必须为独立的正式文件",
            ));
        }
        let parent = Path::new(d).parent().and_then(Path::to_str).unwrap_or("/");
        body.push_str(&format!(
            "parent={}\ndest={}\nlock={}\n",
            shell_quote(parent),
            shell_quote(d),
            shell_quote(&lock_path(d, parent))
        ));
        body.push_str(&INSTALL.replace("@SUDO@", &sp));
    }
    if let Some(s) = script {
        let args = if policy.clear_args {
            &[][..]
        } else if args_override.is_empty() {
            &server.remote_script_args[..]
        } else {
            args_override
        };
        let quoted = expand_remote_args(
            args,
            env_id,
            target,
            dest.as_deref().unwrap_or(staged),
            staged,
            &server.remote_app_dir,
            name,
            branch,
            commit,
            false,
        );
        body.push_str(&format!(
            "\nstart script \"$actor\"\n{sp}{} {}\ndone_phase\n",
            shell_quote(s),
            quoted.join(" ")
        ));
    }
    let source_hash = options
        .owner
        .and_then(|g| g.source(staged))
        .map(|(_, digest)| digest);
    let transferred = options.owner.is_some_and(|g| g.take(staged));
    let owned = transferred && !server.keep_uploaded_artifact;
    let cmd = format!(
        "token={token}\nactor={actor}\nattempt={attempt}\nstage={}\nexpected={}\nown={}\nretain={}\n{}{}",
        shell_quote(staged),
        shell_quote(source_hash.as_deref().unwrap_or_default()),
        u8::from(owned),
        u8::from(policy.retain_on_failure),
        WRAPPER.replace("@SUDO@", &sp),
        body
    );
    let status = RefCell::new(DeliveryReceipt {
        attempt,
        artifact_sha256: source_hash,
        owns_upload: transferred,
        keep_uploaded: server.keep_uploaded_artifact,
        policy: policy.clone(),
        target: scrubber.scrub(target),
        connection_id: options.connection.to_owned(),
        staged: (!staged.is_empty()).then(|| scrubber.scrub(staged)),
        destination: dest.as_ref().map(|d| scrubber.scrub(d)),
        mode: delivery_mode(!staged.is_empty(), dest.is_some(), script.is_some()).into(),
        ..Default::default()
    });
    let transport = run_remote_transport_cmd(
        &tools.ssh(),
        &build_ssh_args(server, creds, &cmd),
        server,
        creds,
        tools,
        scrubber,
        log,
        false,
        server.use_sudo,
        cancel,
        None,
        &|line| {
            if !observe(&mut status.borrow_mut(), &line, &token) {
                if !line.is_empty() {
                    on_line(line);
                }
            } else if let Some(name) = line.strip_prefix(&format!("{token} start ")) {
                on_line(format!("[子阶段] {name}"));
            }
        },
    );
    let mut r = status.into_inner();
    let mut lines = Vec::new();
    match transport {
        Ok((code, tail)) => {
            lines = tail
                .into_iter()
                .filter(|l| !l.starts_with(&token))
                .collect();
            if r.transport_code != Some(code) {
                r.error = Some(format!(
                    "传输退出码 {code}，缺少匹配的完整回执，须先核验远端"
                ));
                r.main_code = None;
            } else if code != 0 {
                r.error = Some(format!(
                    "{} · 主流程退出码 {code}",
                    r.failed_phase.as_deref().unwrap_or("远端部署")
                ));
            }
            r.transport_code = Some(code);
        }
        Err(e) => {
            r.main_code = None;
            r.cancelled = e.kind() == io::ErrorKind::Interrupted;
            r.error = Some(scrubber.scrub(&e.to_string()));
        }
    }
    for w in &r.warnings {
        on_line(format!("[WARN] {w}"));
    }
    Ok((r, lines))
}
