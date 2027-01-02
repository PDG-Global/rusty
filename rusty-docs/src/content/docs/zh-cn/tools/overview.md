---
title: 工具概览
description: Rusty 可用的所有工具概览
---


## 内置工具

Rusty 提供一组内置工具，供 LLM 在对话中调用。每个工具都有既定的权限级别与用途。

| 工具 | 权限 | 说明 |
|------|------------|-------------|
| `file_read` | ReadOnly | 读取文件内容，可选偏移与行数上限 |
| `file_write` | Write | 创建或覆盖文件 |
| `file_edit` | Write | 精确字符串匹配替换编辑 |
| `apply_patch` | Write | 应用多文件补丁（新增、更新、删除文件） |
| `bash` | Execute（只读命令按 ReadOnly 计算） | 执行 shell 命令 |
| `grep` | ReadOnly | 跨文件正则搜索 |
| `glob` | ReadOnly | 文件通配符匹配 |
| `web_fetch` | ReadOnly | 从 URL 获取内容（带 SSRF 防护） |
| `todowrite` | None | 结构化任务列表管理 |
| `note` | None | 会话级暂存区，用于记录观察 |
| `memory` | None | 每项目的持久化记忆（保存、搜索、列出、删除） |
| `agent` | Write（新建 explore 子代理按 ReadOnly 计算） | 为复杂任务派生子代理 |
| `task_output` | None | 查看后台子代理的状态并获取结果 |
| `task_stop` | None | 停止后台子代理 |
| `question` | None | 向你提问，并提供可选项 |
| `enter_plan_mode` | None | 切换到 plan 模式进行只读调查 |
| `exit_plan_mode` | None | 提交计划供你批准，并退出 plan 模式 |

## 权限级别

工具在四种权限级别之一下运行：

- **None**：无需特殊权限。始终允许。
- **ReadOnly**：可读取数据，但不能修改文件或系统状态。
- **Write**：可在工作目录中创建或修改文件。
- **Execute**：可运行系统命令。bash 工具按命令逐一分类。

各级别在不同模式下如何处理，见[权限](/zh-cn/configuration/permissions/)。

## 工作目录检查

所有文件工具都通过 `resolve_path()` 检查路径。路径会被规范化（解析符号链接与 `..` 组件），并且必须位于工作目录内。在所有权限模式下，工作目录外的路径都会被拒绝。写入受保护文件（例如凭据、shell 启动文件和 `.git/hooks`）总是先询问。

这些检查针对 TOCTOU 符号链接竞态做了加固：

- **写入前校验**：通过 `verify_not_escaping_symlink()` 在创建文件前检查。
- **写入后再校验**：通过 `verify_no_symlink_escape()` 在写入后确认。
- 避免在 `canonicalize()` 之前调用 `path.exists()`，以防止竞态条件。

bash 工具使用 `check_bash_paths()` 在执行前校验命令中的类路径 token 与重定向目标。Bypass 模式会跳过这项检查。

:::caution
这些检查不是操作系统沙箱。bash 命令以你的用户权限运行，路径检查也只能看到命令本身写出的路径。
:::

## 工具定义

每个工具都暴露：

- **名称**：唯一标识符
- **描述**：工具的作用
- **输入 schema**：定义可接受参数的 JSON Schema
- **权限级别**：工具所需的权限

LLM 在对话开始时接收工具定义，并可通过名称配合结构化参数来调用它们。
