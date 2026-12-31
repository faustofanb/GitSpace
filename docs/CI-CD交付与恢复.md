# CI/CD 交付、配置与部分恢复

适用于工作区 **CI/CD v2 引擎**（v1 执行器已退役，`v2/migrate.rs` 仅保留旧配置兼容读取与迁移）。关联 [架构与交互设计 · 6.5](./02-架构与交互设计.md#65-cicd-v2-dag-编排与交付引擎) 与 [项目主页](../README.md)。

> [!WARNING]
> **接手一次失败运行**
> 在「历史」选原运行，先看「战情」的失败步骤和子阶段，再生成恢复计划。线上状态、外部发布和版本未经核对时不要执行。旧记录中出现“完成”或“权限不足”字样不能证明业务成功。原运行保留原判定。

```mermaid
flowchart LR
    Config["正式 v2 配置 (环境 / 连接 / 凭据引用)"] --> Plan["execution_plan (静态校验, 不连远端)"]
    Plan --> Run["DAG 调度执行 (checkout → command → archive → http/ssh → verify)"]
    Run -->|"成功"| Receipt["保存运行回执 / 制品摘要 / 部署证据"]
    Run -->|"失败 / 超时 / 未知"| Triage["查看战情与脱敏日志"]
    Triage --> Resume["cicd_resume_plan (仅核验或局部重算子图)"]
    Resume -->|"已核实历史制品"| DeployOnly["仅发布历史制品 (重新验摘要与指纹)"]
```

## 配置、模板和交付

1. 进入「运维 → CI/CD」，在「配置」维护环境和连接。相同连接 ID 可以在不同环境绑定不同服务器。HTTP API、Webhook、SSH 和本地脚本各自使用对应类型。生产审批、人工验收保护和 Git 推送许可分别生效。
2. 外部凭据放在环境绑定的受保护文件（`0600`）。环境变量编辑中以 `secrets.RELEASE_TOKEN` 作键，值填凭据文件中的键名，如 `SANDBOX_TOKEN`。步骤引用 `${{ secrets.RELEASE_TOKEN }}`。不要粘贴值。未映射的旧键保留原解析方式。
3. 编排页按仓库、服务和制品边界添加模板节点。常规构建可选通用命令、构建上传或 Web 静态站点。选 SSH 上传和远端部署可独立调度。跨节点引用须声明可达依赖，如 `${{ jobs.pack.artifacts.bundle.path }}`，同节点只引用之前的步骤。阶段栅栏在本次选中的子图内生效。
4. Web 构建可在命令步骤设置前置安装。参数向量为 `["pnpm","install","--frozen-lockfile"]`。已有显式安装避免重复自动安装，保留工作目录依赖构建判断。是否需要 `build:deps` 取决于项目脚本与依赖状态。不要把整个命令放进一个参数。
5. 对 WGT，优先选分开的构建、发布节点。按应用设置源码、版本文件、输出名称、制品校验和依赖。构建输出版本名、版本码、文件大小及摘要。发布节点从对应构建节点取版本和制品。旧复合模板仍可编辑。拆分依据生效阶段，内置模板仍有原协议和默认字段，使用其他平台前要修改接口。
6. HTTP 步骤按接口配置方法、连接、路径、请求头、JSON 或 multipart、成功状态码、业务断言及提取。行式断言可写 `code in 0,200`，响应中的凭据用 `token=secret:data.token`，后续同节点引用 `${{ steps.login.outputs.token }}`。文本用 `{"title":"${{ inputs.title }}"}`，非文本用 `{"size":${{ jobs.pack.artifacts.bundle.bytes }}}`。后者必须为完整 JSON 值。仅安全方法自动轮询。原模板中的 POST 重试字段不会自动重放写请求。

### 处理成功响应中的可选字段

未配置缺省值时，字段缺失仍会中断该步骤。若发布协议明确允许缺省值，在 GET 步骤先设置业务码等值或集合断言，再于「提取输出」填写 `region=data.profile.region | staging=west`。接口有值时优先使用接口返回值。仅在指定环境、响应容器有效且字段缺失、为 null 或为空白时使用缺省值，并记录告警。其他环境、敏感输出、写入请求以及 HTTP 或业务校验失败均不回退。

MCP 可通过 `cicd_change_plan` 预览单个输出的改动。指定流水线、节点和步骤，设置 `field` 为 `http_fallback`，`value` 为 `{"environment":"staging","output_key":"region","default":"west"}`。将 `default` 设为 null 可移除此环境的回退。生产环境或开启人工审批保护（`production || require_approval`）时禁止通过 `cicd_change_apply` 写入 `http_fallback`，同时保护内联 `HttpRequest` URL 与 `LocalScript` 步骤。核对计划后使用同一会话和版本通过 `cicd_change_apply` 保存。保存不会发送 HTTP 请求。

### 提取步骤组并在三个应用使用

打开节点检查器的「步骤组」。以下为合成请求，ID 替换为当前流水线中实际存在的 ID。先预览范围，再确认保存。

```json
{"action":"capture","template":"release","steps":["login","upload","publish"]}
```

在三个独立发布节点分别提交以下请求。每行是一次操作，追加到现有步骤之后。不要同时保留同一业务的旧发布步骤及新副本。

```json
{"action":"attach","template":"release","scope":"a","connection":"api","target":"alpha"}
{"action":"attach","template":"release","scope":"b","connection":"api","target":"beta"}
{"action":"attach","template":"release","scope":"c","connection":"api","target":"gamma"}
```

组内步骤和 HTTP 提取输出按 scope 区分。连接覆盖应用于组中相关步骤，target 对应 SSH 目标。请使用协议类型相符的连接。跨组输入、应用变量、外部节点引用和具名制品要逐项核对。可只编辑一个实例的普通步骤，保留局部差异。

修改来源节点的登录、鉴权、上传等步骤后，按实际顺序再次 capture。同一模板新增不可变版本。对各应用分别预览 `{"action":"upgrade","template":"release","scope":"a","version":2}`。升级比较旧版、当前实例与新版，保留不冲突的本地字段，数组整体比较。缺失步骤、实例定位失败或同字段冲突时停止。解除关联可用 `{"action":"detach","template":"release","scope":"a"}`，已展开的普通步骤仍在。当前没有任意参数类型的完整应用模板管理器。

### SSH 模式与身份

| 交付方式 | 暂存来源 | 目标路径 | 脚本 |
| --- | --- | --- | --- |
| 直接交付 | 上传步骤的 remote_staged | 清空 | 步骤指定或继承 |
| 原子替换后执行 | 同上 | 同一连接上的正式文件 | 步骤指定或继承 |
| 仅原子落盘 | 同上 | 正式文件 | 勾选禁用继承脚本 |
| 仅执行脚本 | 空 | 空 | 步骤指定或继承 |

脚本参数按 JSON 字符串数组逐项传递。默认空数组沿用连接参数，桌面「显式空参」阻止继承。有效参数和共享环境可从步骤编辑器、执行确认框或 MCP 查看。静态预览隐藏常量，运行时才解析动态值。清空一个共用步骤的落盘字段会影响全部共用环境。

| 占位符 | 运行时含义 |
| --- | --- |
| `{remote_staged}` | 实际上传或补传后的路径 |
| `{remote_artifact}`、`{artifact}` | 有目标时为正式文件，否则为实际暂存 |
| `{remote_app_dir}` | 连接的应用目录 |
| `{target}` | 步骤目标键 |
| `{artifact_name}` | 已知本地制品名，外部来源退回路径文件名 |

静态计划不连接服务器。真实运行会在审批后检查可判定的 SSH 条件。上传用户排他创建 v2 暂存，负责清理自己登记的文件。若有 sha256sum 或 shasum，会在落盘前核对实际暂存摘要，内容不同时停止。缺少两种工具时保留“未核验”，不把本地摘要当作远端证据。原子模式多一次远端复制，目标目录约需额外一个制品的可用空间。同目录锁保护正式文件，目标临时文件根据独立尝试号和 mktemp 创建。复制、重命名和未消费临时文件清理由同一身份执行。移动成功立即解除登记。正式文件、外部文件和脚本私有资源不由该清理器删除。

远端需支持 POSIX sh 的退出陷阱、mktemp、mkdir、cp、mv、rm、rmdir、dirname 和对应权限。目标父目录链拒绝符号链接。不要放宽目录权限。目标临时文件的初始权限通常较严，正式文件读权限及服务用户须在目标环境另验。历史锁残留须人工核对，不能自动强删。仅脚本模式或多个客户端直接操作相同业务资源时，另需配置互斥或业务侧锁。

## 看结果和恢复

- 已收到完整匹配回执、主码为零且配置的健康检查通过时，普通清理失败显示告警，下游可继续。未配置独立健康检查时不会标成通过。强制清理失败会阻断下游。
- HTTP 请求步骤与 Shell/SSH 进程退出码分离展示：HTTP 步骤显示 `HTTP 200` / `HTTP 201` / `HTTP 204` 或已配置的允许状态码（绿色），未达预期状态显示红色，HTTP 200 但业务校验失败并行显示 `HTTP 200` 与红色「业务校验失败」，无 HTTP 响应的网络/超时/DNS 错误显示「无 HTTP 响应」（不伪造 `0`）；普通命令与 SSH 步骤保留 `exit 0` / 非零退出码语义。历史运行记录兼容按步骤类型与状态展示 `HTTP <状态码>`，MCP `cicd_run_get` 保留历史 `exit_code` 字段并新增 `http_status`、`process_exit_code`、`http`、`warning_count` 与 `code_badges`。
- HTTP 步骤日志在脱敏后记录请求方法、安全接口路径（剥离主机、查询串、片段并将模板动态段替换为 `[动态段]`）、请求类型、Multipart 文件名/大小/短摘要、重试次数与耗时、逐项断言结果（遇首错即停，未执行项明确标注）、输出变量提取状态与环境兜底告警及步骤摘要。无法确认安全的响应标量或含签名 URL 仅在同次运行内存上下文供下游消费，持久化与回显统一显示 `[已隐藏]`（续跑不会回灌占位值）；历史日志缺失的明细不反向补造。
- 业务返回非零保留首个失败阶段与主码。清理警告单列。连接中断、回执缺失、取消或传输码冲突需核验。日志筛选可看警告、子阶段、首末错误上下文，复制仍含完整已脱敏输出。依据节点和步骤 ID 回编排检查器查字段。
- 可选脚本进度每行一个 JSON 对象，如 `{"event":"deployment_progress","phase":"verify","target":"unit","status":"completed","message":"check finished"}`。仅采集摘要，最多 128 条，每行小于 4096 字节。不会从进度推断部署、回滚或健康成功。
- 在历史中选择已完成的「仅构建」运行。存在有摘要的通过制品及未执行节点时，战情提供「仅发布历史制品」。核对关联任务、提交、版本、SHA-256、当前环境和外部系统。运行前重新验证路径、文件类型、长度、摘要和配置指纹。仅发布适用于已拆分的流程。历史文件缺失或变更时禁止复用。
- 「恢复计划」显示复用、局部核验、潜在副作用和阻断原因。独立 SSH 步骤可在已知部署完成后仅重做独立健康检查，或仅核验并清理强制策略下失败的自有上传暂存。后者需要原连接、原策略、生成路径和远端 sha256sum。多项清理失败、摘要不足或其他不确定情形须单独排查。
- 对已见脚本开始、有制品摘要、没有强制清理义务的独立未知 SSH 节点，须先从外部核对线上版本、健康和副作用，再填写核验工单号，审批后跳过该节点。工单号是人工声明，应用不会访问工单系统认证。原结果保持未知。其他未知操作、显式业务失败、旧记录证据不足时不允许自动重放。
- 只运行某个服务，在确认框填写 `api-upload,api-deploy` 后点「重算本次范围」。显式依赖需要已复用结果或包含在范围中。加前缀 `+api-deploy` 会包含尚未复用的上游，可能包括构建，须核对后再确认。范围调整不更改长期启用状态。已完成发布不通过普通续跑重做。全新部署须另行评估副作用并审批。
- 版本检查覆盖当前可读取的版本文件及已保留的本区历史。后续同环境运行可能保守阻断。平台已提交、已生效还是仅生成，需用独立证据区分。不要把普通恢复当作回滚。

## 配置来源和冲突

> [!NOTE]
> CI/CD v1 执行器已退役，当前仅 **v2 正式配置与执行引擎** 为权威实现（`v1` 仅保留旧配置的兼容读取与迁移转换）。

桌面与 MCP 用同一版本检查、校验、锁（基于 `flock` 的 `<path>.flock`，`0600`、`O_NOFOLLOW | O_NONBLOCK`）、备份、原子写入和回读。旧运行不批量修改，运行按已确认快照执行。私有日志文件在 `0700` 目录下以 `0600` 创建，子进程仅继承清洗后的工具链与代理环境变量，单行输出与缓冲均设有界上限（64 KiB / 4,096 行）。正式配置有变更时重新生成计划。保存失败可重试，或明确放弃当前草稿重读磁盘版。文件损坏时保留原件，先检查解析位置、权限和最近备份。恢复原件属于另行核对的维护操作，不能用默认模板覆盖。

YAML 是显式导出快照，配置保存会校验序列化往返，不在客户仓库自动写文件。导出到 `.gitspace/pipelines/<id>.yaml`，摘要头用于检查外部编辑。已改写或无管理标记的旧文件要先比对保留。导入展示节点和步骤影响，确认后替换同 ID 流水线。导出的是展开后的流水线，工作区级模板库、实例关联和凭据不会随单条流水线完整迁移。

## MCP 实例

以下是客户端调用示意，`call` 表示现有工作区 MCP 客户端的工具调用。只使用合成 ID。状态、日志、回执和计划都是查询，`cicd_change_apply` 会修改正式配置并触发刷新，不会执行部署。

```js
const workspace = "sandbox"
const pipeline_id = "main"
const status = await call("cicd_status", {workspace})
const view = await call("cicd_execution_plan", {workspace, pipeline_id})
const field = (job_id, step_id, field, value) =>
  ({pipeline_id, job_id, step_id, field, value})
const preview = rows => call("cicd_change_plan", {
  workspace, changes_json: JSON.stringify(rows)
})
// 仅在已审阅、获授权且工作区策略允许时，使用原会话和完全相同的变更字符串。
async function applyReviewed(rows, plan) {
  const result = await call("cicd_change_apply", {
    workspace, changes_json: JSON.stringify(rows),
    expected_version: plan.expected_version, plan_id: plan.plan_id
  })
  const current = await call("cicd_status", {workspace})
  if (result.saved_version !== current.revision) throw Error("配置又有变化")
  return call("cicd_execution_plan", {workspace, pipeline_id})
}
```

1. **批量切换连接**：从 view 中核对各应用 HTTP 步骤和同名连接。仅选择要切换的步骤，保留版本、脏仓策略和推送开关。逐项检查 effects 中的两个环境。
2. **构建前安装**：仅允许对空前置命令设置受限的依赖安装参数。
3. **SSH 直传**：清空目标传 JSON null。脚本参数传 null 恢复继承，传 [] 表示显式无参。空字符串与 null 在字段存储中区分，未列入请求的字段保持原值。受保护字段不接受任意 JSON 补丁。

```js
const apps = ["mobile-a","mobile-b","mobile-c"]
const links = apps.flatMap(job => ["login","upload","publish"].map(
  step => field(job, step, "connection_id", "api-b")))
const linkPlan = await preview(links)
const install = [field("web","build","pre_cmd",["pnpm","install","--frozen-lockfile"])]
const installPlan = await preview(install)
const ssh = await call("cicd_execution_plan", {workspace,pipeline_id,job_id:"api-deploy",step_id:"deploy"})
const direct = [field("api-deploy","deploy","remote_dest_path",null)]
const directPlan = await preview(direct)
// 经授权才调用 applyReviewed(direct, directPlan)。应用后其余计划需重新生成。
```

4. **连续两轮补传**：沿 parent 和 root 查原始上传节点、reuse、制品摘要和回退配置。历史 remote_staged 只是历史值。
5. **只看后端上传和部署**：核对 missing_dependencies 及恢复范围，执行仍由人工在桌面确认。
6. **提取发布协议**：先比较三个应用的步骤与连接。整组请求中 step_id 仅用于标注来源，实际选择由 steps 指定。
7. **预览三实例升级**：新版本须已捕获。逐个生成计划，查看冲突和本地覆盖。新增可执行步骤不能直接通过 MCP 应用。
8. **使用已验证的 WGT 包**：查询原构建记录和未执行发布步骤。若已有创建记录、版本不明或需要重做升位，停止并核对发布平台。下列查询不执行发布。

```js
const run = run_id => call("cicd_run_get", {workspace,run_id})
const resume = run_id => call("cicd_resume_plan", {workspace,run_id})
const last = await run("attempt-3")
const parent = await run(last.parent)
const original = await run(last.root)
const review = await resume("attempt-3")
const backend = await call("cicd_execution_plan", {
  workspace, pipeline_id, job_ids:"api-upload,api-deploy"
})
const capture = await preview([field("source","login","composition",
  {action:"capture",template:"release",steps:["login","upload","publish"]})])
for (const [i,job] of apps.entries()) {
  const scope = ["a","b","c"][i]
  const plan = await preview([field(job,scope+"_login","composition",
    {action:"upgrade",template:"release",scope,version:2})])
}
const artifact = await run("build-verified")
const remaining = await resume("build-verified")
```

变更批次上限为 64 项。计划标识绑定工作区、会话、配置版本和变更原文。引用错误、版本冲突、人工保护或策略拒绝时，保留原始差异重新核对。计划不授予 SSH、删除、提交、推送、生产执行或回滚权限。
