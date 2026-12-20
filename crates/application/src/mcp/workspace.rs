//! 工作区级常驻 MCP 协议层（纯逻辑、零 I/O）。
//! 提供工作区发现、需求建档/状态流转、文档检索/读写、隔离工作树管理与仓库只读状态查询共 12 项工具。

use serde_json::{Map, Value, json};
use uuid::Uuid;

/// 支持协商的 MCP 协议版本列表（按优先级）。
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// 普通字符串参数最大字节长度。
const MAX_STR_LEN: usize = 1024;
/// 正文参数 `body` 最大字节长度。
const MAX_BODY_LEN: usize = 256 * 1024;

/// 工具参数类型约束。
#[derive(Clone, Copy)]
enum ParamKind {
    Str,
    Body,
    Limit,
}

/// 单个工具参数描述。
#[derive(Clone, Copy)]
struct ParamSpec {
    name: &'static str,
    description: &'static str,
    kind: ParamKind,
    required: bool,
}

const fn p_str(name: &'static str, description: &'static str, required: bool) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Str,
        required,
    }
}

const fn p_body(name: &'static str, description: &'static str, required: bool) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Body,
        required,
    }
}

const fn p_limit(name: &'static str, description: &'static str) -> ParamSpec {
    ParamSpec {
        name,
        description,
        kind: ParamKind::Limit,
        required: false,
    }
}

/// 固定工具定义表，同时驱动 JSON Schema 导出与运行时参数校验。
#[derive(Clone, Copy)]
struct WsTool {
    name: &'static str,
    description: &'static str,
    write: bool,
    params: &'static [ParamSpec],
}

const WORKSPACE_TOOLS: &[WsTool] = &[
    WsTool {
        name: "workspace_list",
        description: "列出本机 GitSpace 已登记的全部工作区（ID、根路径、仓库数与当前活动标记）。",
        write: false,
        params: &[],
    },
    WsTool {
        name: "workspace_overview",
        description: "查看指定工作区概况、已登记仓库清单、文档库状态与需求数量统计。",
        write: false,
        params: &[p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false)],
    },
    WsTool {
        name: "requirement_list",
        description: "列出工作区需求，支持按状态与关键词筛选。",
        write: false,
        params: &[
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
            p_str("state", "筛选状态：new / active / review / done", false),
            p_str("query", "按编号或标题模糊筛选", false),
        ],
    },
    WsTool {
        name: "requirement_get",
        description: "读取单条需求详情、元数据、关联工作树与正文。",
        write: false,
        params: &[
            p_str("id", "需求编号（如 REQ-20261220-007）", true),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "requirement_create",
        description: "在工作区文档库创建规范需求文档（自动分配编号、校验 Frontmatter 与唯一一级标题）。",
        write: true,
        params: &[
            p_str("title", "需求标题", true),
            p_str(
                "slug",
                "可选简短需求概述（用于目录、工作树与分支名；若工作区配置 task.slug_style=zh_short，传纯英文或超长会报错并要求调用方重新生成简短中文）",
                false,
            ),
            p_body("body", "需求正文（Markdown，若无一级标题将自动补齐）", true),
            p_str("id", "可选自定义需求编号，留空自动按 REQ-YYYYMMDD-NNN 递增", false),
            p_str("state", "初始状态：new / active / review / done（默认 new）", false),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "requirement_set_state",
        description: "更新轻量需求状态（new / active / review / done）；受管项目需求须经交付流程。",
        write: true,
        params: &[
            p_str("id", "需求编号", true),
            p_str("state", "目标状态：new / active / review / done", true),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "doc_search",
        description: "检索工作区文档库及自动识别的 @project 项目架构文档。",
        write: false,
        params: &[
            p_str("query", "检索关键词", true),
            p_str("kind", "可选类型过滤：requirement / knowledge / project", false),
            p_limit("limit", "返回条数上限（1..=50，默认 20）"),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "doc_read",
        description: "读取单篇文档或 @project 项目文档正文与元数据（项目文件受敏感过滤保护）。",
        write: false,
        params: &[
            p_str("id_or_path", "文档 ID 或相对路径", true),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "doc_upsert",
        description: "创建或更新文档库中的知识/需求文档（拒绝写入 @project 只读项目文档）。",
        write: true,
        params: &[
            p_str("id", "文档稳定 ID", true),
            p_str("title", "文档标题", true),
            p_body("body", "Markdown 正文", true),
            p_str("kind", "新建时的文档类型：knowledge（默认）或 requirement", false),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "worktree_list",
        description: "列出工作区已登记仓库的主检出与全部隔离任务工作树。",
        write: false,
        params: &[
            p_str("repo", "可选仓库相对路径键（如 \".\"）", false),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "worktree_create",
        description: "为需求创建或幂等复用隔离任务工作树（不执行自动提交、推送或合并）。",
        write: true,
        params: &[
            p_str("req_id", "需求编号", true),
            p_str(
                "slug",
                "可选简短需求概述（若工作区配置 task.slug_style=zh_short，即使手填纯英文或超长也会报错并要求调用方重新生成简短中文；留空则按需求简称/标题校验推导）",
                false,
            ),
            p_str("repo", "仓库相对路径键（单仓工作区可省略）", false),
            p_str("base_branch", "可选基准分支（默认主检出当前分支或 main）", false),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
    WsTool {
        name: "repo_status",
        description: "只读查询指定仓库或隔离工作树的分支、HEAD 提交与变更文件摘要。",
        write: false,
        params: &[
            p_str("repo", "可选仓库相对路径键（如 \".\"）", false),
            p_str("worktree_path", "可选已挂载工作树绝对或相对路径", false),
            p_str("workspace", "工作区 UUID、根路径或唯一目录名（可省略）", false),
        ],
    },
];

impl WsTool {
    fn schema(self) -> Value {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let prop = match p.kind {
                ParamKind::Str => json!({
                    "type": "string",
                    "description": p.description,
                    "maxLength": MAX_STR_LEN,
                }),
                ParamKind::Body => json!({
                    "type": "string",
                    "description": p.description,
                    "maxLength": MAX_BODY_LEN,
                }),
                ParamKind::Limit => json!({
                    "type": "integer",
                    "description": p.description,
                    "minimum": 1,
                    "maximum": 50,
                }),
            };
            properties.insert(p.name.to_owned(), prop);
            if p.required {
                required.push(Value::String(p.name.to_owned()));
            }
        }
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": !self.write,
                "openWorldHint": false,
                "destructiveHint": false,
            },
        })
    }

    fn validate_args(self, args: &Value) -> Result<(), String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "参数必须是 JSON 对象".to_owned())?;
        for key in obj.keys() {
            if !self.params.iter().any(|p| p.name == key) {
                return Err(format!("不支持的参数：{key}"));
            }
        }
        for spec in self.params {
            let Some(val) = obj.get(spec.name) else {
                if spec.required {
                    return Err(format!("缺少必填参数：{}", spec.name));
                }
                continue;
            };
            if val.is_null() && !spec.required {
                continue;
            }
            match spec.kind {
                ParamKind::Str => {
                    let Some(s) = val.as_str() else {
                        return Err(format!("参数 {} 必须是字符串", spec.name));
                    };
                    if s.len() > MAX_STR_LEN {
                        return Err(format!("参数 {} 超过长度上限", spec.name));
                    }
                    if spec.required && s.trim().is_empty() {
                        return Err(format!("参数 {} 不能为空", spec.name));
                    }
                }
                ParamKind::Body => {
                    let Some(s) = val.as_str() else {
                        return Err(format!("参数 {} 必须是字符串", spec.name));
                    };
                    if s.len() > MAX_BODY_LEN {
                        return Err(format!("参数 {} 超过长度上限", spec.name));
                    }
                    if spec.required && s.trim().is_empty() {
                        return Err(format!("参数 {} 不能为空", spec.name));
                    }
                }
                ParamKind::Limit => {
                    let Some(n) = val.as_i64() else {
                        return Err(format!("参数 {} 必须是整数", spec.name));
                    };
                    if !(1..=50).contains(&n) {
                        return Err(format!("参数 {} 必须在 1..=50 之间", spec.name));
                    }
                }
            }
        }
        Ok(())
    }
}

/// 由工作区适配器实现的工具分派端口。
pub trait WorkspaceHandler {
    /// 执行已完成协议与 Schema 校验的单次工作区级工具调用。
    fn invoke(&self, client: Uuid, name: &str, args: &Value) -> Result<Value, String>;
}

/// 工作区级常驻 MCP 会话状态机（无 I/O、无状态持久化）。
pub struct WorkspaceSession {
    client: Uuid,
    initialized: bool,
}

impl Default for WorkspaceSession {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceSession {
    /// 创建全新的独立客户端会话身份。
    pub fn new() -> Self {
        Self {
            client: Uuid::new_v4(),
            initialized: false,
        }
    }

    /// 获取本会话的审计关联 ID。
    pub fn client(&self) -> Uuid {
        self.client
    }

    /// 将原始请求映射为固定工具名或拒绝类别，避免把用户输入写入审计字段。
    pub fn command(v: &Value) -> &'static str {
        match v["method"].as_str() {
            Some("tools/call") => WORKSPACE_TOOLS
                .iter()
                .find(|t| v["params"]["name"] == t.name)
                .map_or("denied", |t| t.name),
            Some("initialize") => "initialize",
            Some("tools/list") => "tools/list",
            Some("ping") => "ping",
            _ => "protocol",
        }
    }

    /// 是否为会变更文档库或工作树的写工具。
    pub fn is_write_tool(name: &str) -> bool {
        WORKSPACE_TOOLS
            .iter()
            .find(|t| t.name == name)
            .is_some_and(|t| t.write)
    }

    /// 处理单条 UTF-8 JSON-RPC 2.0 消息；通知不返回响应帧。
    pub fn handle(&mut self, v: &Value, handler: &impl WorkspaceHandler) -> Option<Value> {
        let id = &v["id"];
        let err_reply = |code: i32, msg: &str| {
            let reply_id = if id.is_string() || id.is_i64() {
                id.clone()
            } else {
                Value::Null
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": reply_id,
                "error": { "code": code, "message": msg },
            }))
        };
        if v["jsonrpc"] != "2.0" {
            return err_reply(-32600, "Invalid JSON-RPC version");
        }
        let Some(method) = v["method"].as_str() else {
            return err_reply(-32600, "Missing method");
        };
        if v.get("id").is_none() {
            // 通知不触发任何工具调用，也不输出响应字节。
            if method == "notifications/initialized" {
                self.initialized = true;
            }
            return None;
        }
        if !id.is_string() && !id.is_i64() {
            return err_reply(-32600, "Invalid request id");
        }
        let params = v.get("params").unwrap_or(&Value::Null);
        let result = match method {
            "ping" => json!({}),
            "initialize" => {
                let negotiated = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .filter(|ver| PROTOCOL_VERSIONS.contains(ver))
                    .unwrap_or(PROTOCOL_VERSIONS[0]);
                self.initialized = true;
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "gitspace",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "GitSpace 工作区级 MCP：先调用 workspace_list 确认已登记工作区，再通过 requirement_*、doc_*、worktree_* 与 repo_status 协同管理需求、文档与隔离工作树。不提供自动提交、推送或合并。",
                })
            }
            _ if !self.initialized => return err_reply(-32002, "Server not initialized"),
            "tools/list" => {
                let tools: Vec<Value> = WORKSPACE_TOOLS.iter().map(|t| t.schema()).collect();
                json!({ "tools": tools })
            }
            "tools/call" => self.call_tool(params, handler),
            _ => return err_reply(-32601, "Method not found"),
        };
        Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }))
    }

    fn call_tool(&self, params: &Value, handler: &impl WorkspaceHandler) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return tool_error("缺少工具名称");
        };
        let Some(spec) = WORKSPACE_TOOLS.iter().find(|t| t.name == name) else {
            return tool_error(format!("未知工具：{name}"));
        };
        let empty = Value::Object(Map::new());
        let args = params.get("arguments").unwrap_or(&empty);
        if let Err(msg) = spec.validate_args(args) {
            return tool_error(msg);
        }
        match handler.invoke(self.client, name, args) {
            Ok(payload) => json!({
                "content": [{ "type": "text", "text": payload.to_string() }],
                "isError": false,
            }),
            Err(msg) => tool_error(msg),
        }
    }
}

fn tool_error(msg: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg.into() }],
        "isError": true,
    })
}

/// 读取全部已注册的工作区级工具名称（供文档与测试核验）。
pub fn tool_names() -> Vec<&'static str> {
    WORKSPACE_TOOLS.iter().map(|t| t.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EchoHandler;
    impl WorkspaceHandler for EchoHandler {
        fn invoke(&self, _client: Uuid, name: &str, args: &Value) -> Result<Value, String> {
            Ok(json!({ "tool": name, "args": args }))
        }
    }

    #[test]
    fn initializes_lists_all_twelve_tools_and_validates_params() {
        let mut session = WorkspaceSession::new();
        let handler = EchoHandler;

        // 未初始化前禁止 tools/list
        let early = session.handle(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            &handler,
        );
        assert_eq!(
            early.as_ref().and_then(|v| v["error"]["code"].as_i64()),
            Some(-32002)
        );

        // initialize 成功并协商协议版本
        let init = session.handle(
            &json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"initialize",
                "params":{
                    "protocolVersion":"2025-06-18",
                    "capabilities":{},
                    "clientInfo":{"name":"unit","version":"1.0"}
                }
            }),
            &handler,
        );
        assert_eq!(
            init.as_ref()
                .and_then(|v| v["result"]["protocolVersion"].as_str()),
            Some("2025-06-18")
        );

        // 通知不返回内容
        assert!(
            session
                .handle(
                    &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                    &handler
                )
                .is_none()
        );

        // tools/list 完整导出 12 项工具
        let listed = session.handle(
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
            &handler,
        );
        let count = listed
            .as_ref()
            .and_then(|v| v["result"]["tools"].as_array())
            .map(Vec::len);
        assert_eq!(count, Some(12));
        assert_eq!(tool_names().len(), 12);

        // 拒绝未知参数
        let bad_key = session.handle(
            &json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"workspace_list","arguments":{"extra":"x"}}
            }),
            &handler,
        );
        assert_eq!(
            bad_key.as_ref().and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝缺少必填参数
        let missing = session.handle(
            &json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"requirement_create","arguments":{"title":"t"}}
            }),
            &handler,
        );
        assert_eq!(
            missing.as_ref().and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝越界 limit
        let bad_limit = session.handle(
            &json!({
                "jsonrpc":"2.0","id":6,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":"abc","limit":99}}
            }),
            &handler,
        );
        assert_eq!(
            bad_limit
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 拒绝超长普通字符串
        let long_str = "a".repeat(MAX_STR_LEN + 1);
        let too_long = session.handle(
            &json!({
                "jsonrpc":"2.0","id":7,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":long_str}}
            }),
            &handler,
        );
        assert_eq!(
            too_long
                .as_ref()
                .and_then(|v| v["result"]["isError"].as_bool()),
            Some(true)
        );

        // 合法调用正常分派
        let ok = session.handle(
            &json!({
                "jsonrpc":"2.0","id":8,"method":"tools/call",
                "params":{"name":"doc_search","arguments":{"query":"架构","limit":10}}
            }),
            &handler,
        );
        assert_eq!(
            ok.as_ref().and_then(|v| v["result"]["isError"].as_bool()),
            Some(false)
        );
        assert_eq!(
            WorkspaceSession::command(&json!({
                "method":"tools/call","params":{"name":"worktree_create"}
            })),
            "worktree_create"
        );
        assert!(WorkspaceSession::is_write_tool("worktree_create"));
        assert!(!WorkspaceSession::is_write_tool("workspace_list"));
    }
}
