---
title: 权限
description: 理解 Rusty 的分级权限系统
---


## 权限模式

Rusty 使用分级权限系统来决定哪些工具调用可以直接运行、哪些需要先询问你。共有四种模式：

| 模式 | 说明 |
|------|-------------|
| `default` | 只读工具可直接运行。文件写入和会改变状态的 bash 命令需要先询问。 |
| `accept-edits` | 工作目录内的文件写入无需询问。会改变状态的 bash 命令仍需询问。 |
| `plan` | 只读。Rusty 进行调查并提出计划，在你批准之前不会写入或运行任何东西。 |
| `bypass` | 除受保护文件（见下文）外不再提示。其他所有工具调用都会在模型发出后立即运行。 |

在启动 Rusty 时设置模式：

```bash
rusty --permissions accept-edits
```

在 TUI 中，按 Shift+Tab 可在 default、accept-edits 和 plan 之间循环。

:::caution
Bypass 模式还会跳过 bash 工具对工作目录外路径的检查，因此 bash 命令可以访问你的用户能访问的任何文件。文件工具仍会拒绝工作目录外的路径。目前还没有操作系统级沙箱，所以只应在容器或虚拟机等可随时丢弃的环境中使用 bypass。
:::

## 权限能保护什么

权限模式和审批提示是对模型行为的检查，而不是沙箱：

- 文件工具（`file_read`、`file_write`、`file_edit`、`apply_patch`、`grep`、`glob`）在所有模式下都会拒绝工作目录外的路径。
- bash 命令以你的用户权限运行。在 bypass 以外的模式下，Rusty 会在运行会改变状态的命令前询问，并拒绝那些能看出路径指向工作目录外的命令。
- 写入受保护文件在所有模式下都会先询问。

### 受保护文件

在所有模式下，包括 accept-edits 和 bypass，文件工具在写入受保护文件之前都会询问，任何允许列表条目都无法跳过这一提示。无人可询问时（`--prompt` 运行或子代理），这些写入会被拒绝。

如果路径中的某个组成部分（或连续几个部分）与以下名称之一相同，该路径即受保护：

- 凭据：`.ssh`、`.gnupg`、`id_rsa`、`id_ed25519`、`id_ecdsa`、`id_dsa`、`.netrc`、`.npmrc`、`.pypirc`、`.docker/config.json`、`.aws/credentials`、`.aws/config`、`.kube/config`
- shell 启动文件与用户配置：`.bashrc`、`.bash_profile`、`.bash_login`、`.bash_logout`、`.zshrc`、`.zprofile`、`.zshenv`、`.profile`、`.gitconfig`
- Rusty 自身的设置：`.rusty`
- 在仓库中会运行代码的文件：`.envrc`、`.git/config`、`.git/hooks`、`.vscode`、`.github/workflows`、`.mcp.json`

匹配按完整的路径组成部分进行，不区分大小写，绝不按子串匹配。检查前会先跟随符号链接，因此项目内指向 `.git/hooks` 的链接同样受保护。

bash 命令不在这项检查范围内。

## 权限级别

每个工具都有一个权限级别：

| 级别 | 说明 | 示例 |
|-------|-------------|----------|
| `None` | 无需特殊权限 | `todowrite`、`note`、`memory`、`question`、`task_output`、`task_stop`、`enter_plan_mode`、`exit_plan_mode` |
| `ReadOnly` | 可读取但不能修改 | `file_read`、`grep`、`glob`、`web_fetch` |
| `Write` | 可创建或修改文件 | `file_write`、`file_edit`、`apply_patch`、`agent` |
| `Execute` | 可运行系统命令 | `bash`（按命令逐条分类） |

只读的 bash 命令按 `ReadOnly` 计算，启动新 explore 子代理的 `agent` 调用也是如此。

## Bash 命令分类

bash 工具使用 `classify_bash_command()` 判断命令是否只读。无法识别的命令一律视为会改变状态的命令。

### 只读命令

这些命令无需询问即可运行。在 bypass 以外的模式下，仍会对它们进行工作目录外路径的检查。

- `ls`、`cat`、`head`、`tail`、`wc`、`grep`、`rg`、`diff`、`stat`、`du`、`pwd`、`which`、`whoami`、`date`、`uname`
- 不带 `-exec`、`-ok`、`-delete`、`-fprint` 或 `-fls` 的 `find`；脚本只打印或编辑文本流的 `sed`（没有 `e`、`w`、`W`、`r` 或 `R` 命令或标志，也不带 `-i` 或 `-f`）；不带 `-o` 或 `--compress-program` 的 `sort`；不带 `-o` 的 `tree`；不指定输出文件的 `uniq`
- `git status`、`git log`、`git diff`、`git show`、`git blame` 及其他 git 读取命令，前提是不带 `--output`、`--upload-pack`、`--receive-pack` 或 `--exec` 选项（`git grep` 还要不带 `-O`）
- 列出用法的 `git branch` 和 `git tag`（`-a`、`-v`、`--list`、`--contains` 等），以及不带参数、带 `-v`、`show` 或 `get-url` 的 `git remote`
- `cargo metadata --no-deps`、`cargo version`、`cargo search`、`cargo locate-project`、`cargo verify-project`、`cargo fmt --check`
- `npm list`、`npm view`、不带参数的 `npm version`、不带 `--json` 的 `npm config list`、`pip list`、`pip show`、`docker ps`、`docker logs`
- 每个命令都是只读的管道和命令链（`|`、`&&`、`;`）

### 需要询问的命令

在 `default` 和 `accept-edits` 模式下，这些命令需要批准：

- `git commit`、`git push`、`git checkout`，以及任何带 `-C`、`--git-dir` 或 `--work-tree` 的 git 命令
- `git diff --output=…` 等带 `--output` 的 git 命令、带 `--upload-pack`、`--receive-pack` 或 `--exec` 的 git 命令、`git grep -O`、`git archive`，以及创建、重命名或删除分支、标签和远程仓库
- `rm`、`mv`、`cp`、`mkdir`、`touch`
- `cargo check`、`cargo clippy`、`cargo test`、`cargo doc`、`cargo build`、`cargo run`：编译会运行项目的构建脚本和过程宏，这些都是项目代码
- `cargo tree` 和 `cargo metadata`（不带 `--no-deps`）：它们可能调用项目 cargo 配置中设置的 rustc 包装程序
- 带 `e`、`w`、`W`、`r` 或 `R` 的 `sed` 脚本、`sed -i`、`sed -f`，以及 `sort --compress-program`
- `npx`、`npm install`、`npm test`、`npm version <x>`、`npm config get`/`set`、`npm config list --json`、`pip install`
- `curl`、`ssh`、`python`、`node`，以及其他不在只读列表中的命令
- `env`、`printenv`、`eval`、`source`、`xargs`、`tee`
- 任何包含重定向（`>`）、heredoc、命令替换（`$(...)`、反引号）、通配符、变量或 `..` 的命令

## 允许列表

### 永久允许列表

在提示中选择「始终允许」会把一个条目保存到 `~/.rusty/settings.json` 的 `allowed_tools` 数组中。你也可以手动添加：

```json
{
  "allowed_tools": [
    "bash:cmd:git status",
    "bash:cmd:cargo check",
    "file_write"
  ]
}
```

bash 条目的格式是 `bash:cmd:` 加上完整命令。条目只匹配完全相同的命令字符串，而不是以它开头的命令。其他工具的条目就是工具名本身。`bash:git status` 这类旧格式条目永远不会匹配，这些命令会重新询问。

有些 bash 命令永远不会被保存，也不会匹配任何条目：包含 `;`、`|`、`&`、重定向、通配符、`~`、`..`、变量或命令替换的命令，以 `VAR=value` 开头的命令，以及 `bash -c` 之类的形式。对这些命令，「始终允许」等同于「允许一次」。

使用 `/permissions` 列出已保存的条目，使用 `/permissions remove <条目>` 撤销某一条。

### 会话允许列表

在提示中选择「允许本次会话」后，匹配的调用在本次会话剩余时间内都会被允许。会话条目不会被保存。

## 权限决策流程

工具被调用时，Rusty 按以下顺序检查权限：

1.  **Plan 模式**——若正在规划，只允许只读工具、`None` 级别的工具和 `exit_plan_mode`，其余一律拒绝，无论会话之前处于哪种模式。
2.  **受保护文件**——写入受保护文件总是进入提示，在所有模式下都是如此，任何允许列表都无法跳过。没有提示可用时（例如 `--prompt` 运行），直接拒绝。
3.  **Bypass 模式**——若模式为 `bypass`，允许其余所有调用。
4.  **只读或 None 级别**——`ReadOnly` 或 `None` 级别的工具被允许。
5.  **Accept-edits + Write**——若模式为 `accept-edits` 且工具级别为 `Write`，无需提示直接允许。
6.  **永久允许列表**——调用匹配 `allowed_tools` 中的条目时允许。
7.  **会话允许列表**——你在本次会话中之前允许过此调用时允许。
8.  **提示**——询问你。没有提示可用时拒绝。

### 提示选项

出现提示时，你可以选择：

| 选项 | 说明 |
|--------|-------------|
| 允许一次 | 允许这一次调用 |
| 允许本次会话 | 在本次会话剩余时间内允许 |
| 始终允许 | 保存到设置中的 `allowed_tools` |
| 拒绝 | 阻止此次调用。你可以附上说明，告诉 Rusty 改做什么。 |

## Plan 模式

Plan 模式让 Rusty 在做任何更改之前先进行调查。按 Shift+Tab 可在 default、accept-edits 和 plan 之间循环，或运行 `/plan`（后面可附带任务）。使用 `--permissions plan` 可直接以 plan 模式启动。

1. **调查**：允许只读工具、只读 shell 命令和 explore 子代理，其余一律拒绝，即使在 bypass 模式下也是如此。
2. **提出方案**：Rusty 调用 `exit_plan_mode` 并给出带编号的计划，计划会显示在对话记录中。
3. **批准**：回复 1（批准并自动接受编辑）、2（批准并在编辑前询问）或 3 / 任意文字（附上反馈继续规划）。规划前处于 bypass 模式的会话在批准后会回到 bypass。
4. **执行**：计划的顶层步骤会成为任务列表，Rusty 在同一次运行中实施。

使用 `--prompt` 时无人可询问，因此会打印计划并结束运行，仍处于 plan 模式。
