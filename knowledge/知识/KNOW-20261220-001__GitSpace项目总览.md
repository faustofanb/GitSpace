---
schema_version: 1
id: "KNOW-20261220-001"
workspace: "c0c198fd-20ae-422d-8c67-27a2b6d01e86"
title: "GitSpace 项目总览"
tags: [gitspace, architecture, rust]
---
# GitSpace 项目总览

GitSpace 是面向个人多仓研发的原生桌面工作台，采用 Rust Workspace 与 `gpui-kit`（GPUI 0.3.0）构建，以需求工作流为默认首页，统一整合五个一级视图：**需求、Git、运维、文档、MCP**（外加独立**设置**中心）。

## 模块结构

| Crate | 路径 | 核心职责 |
|---|---|---|
| `gitspace-domain` | `crates/domain/` | 领域模型、身份校验、四级自动配置合并、策略值域验证、Markdown 文档解析 |
| `gitspace-application` | `crates/application/` | 用例编排、权限与版本复核、审阅/交付/文档库装配 |
| `gitspace-git` | `crates/git/` | 系统 Git 子进程封装、历史/引用/差异/Blame 读取、可控取消与单仓动作执行 |
| `gitspace-workspace` | `crates/workspace/` | 本地登记持久化、工作树解析、文档索引（SQLite FTS5）、CI/CD 引擎、外部软件与第三方 AI Agent |
| `gitspace-desktop` | `crates/desktop/` | 原生桌面窗口、多工作区 TAB、异步泳道、GeeTree 风格交互与设置面板 |

## 常用构建与验证命令

```bash
# 最小桌面构建（单作业默认）
cargo --offline build --locked -p gitspace-desktop --bin gitspace

# 格式与静态检查（限定包）
cargo fmt -p gitspace-desktop -- --check
cargo clippy --locked -p gitspace-desktop -- -D warnings

# 核心四库单元测试
cargo test-core
```

## 当前封版基线

- 分支：`main`（已封版 `v0.1.0`，历史旧工作树与临时分支已清理）。
- 启动方式：在仓库根目录运行 `./target/debug/gitspace`。
- 文档入口：[[知识/KNOW-20261220-002__GitSpace架构与交互规范|GitSpace 架构与交互规范]] · [[01-需求规格]] · [[02-架构与交互设计]] · [[03-实施与验收]] · [[06-问题清单与优化路线]]。
