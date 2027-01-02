---
title: Bash
description: 执行 shell 命令并自动分类
---


## 概述

`bash` 工具在工作目录中执行 shell 命令。它使用自动分类器来判定命令是只读，还是需要写入/执行权限。

命令以你的用户权限运行。分类器和审批提示是对模型行为的检查，而不是沙箱。

## 参数

| 参数 | 类型 | 必填 | 说明 |
|-----------|------|----------|-------------|
| `command` | string | 是 | 要执行的 shell 命令 |
| `timeout` | integer | 否 | 超时时间（秒，默认 120） |

## 命令分类

Rusty 会对 bash 命令进行分类，以自动判定权限要求。

### 只读命令

这些命令无需询问即可运行：

**文件检查：** `ls`、`cat`、`head`、`tail`、`wc`、`grep`、`rg`、`file`、`stat`、`du`、`diff`、`tree`（不带 `-o`）、`find`（不带 `-exec`、`-ok`、`-delete`、`-fprint` 或 `-fls`）、`sed`（脚本只打印或编辑文本流：没有 `e`、`w`、`W`、`r` 或 `R`，也不带 `-i` 或 `-f`）、`sort`（不带 `-o` 或 `--compress-program`）

**Git 读操作：** `git status`、`git log`、`git diff`、`git show` 和 `git blame`（不带 `--output`、`--upload-pack`、`--receive-pack`、`--exec` 或 `grep -O`）；列出用法的 `git branch` 和 `git tag`；`git remote`、`git remote -v`、`git remote show` 和 `git remote get-url`

**项目信息：** `cargo metadata --no-deps`、`cargo fmt --check`、`npm list`、`npm view`、`npm config list`（不带 `--json`）、`pip list`、`pip show`

**系统信息：** `uname`、`whoami`、`pwd`、`which`、`date`

### 写入/执行命令

这些命令在 `default` 和 `accept-edits` 模式下需要先询问：

**Git 写操作：** `git commit`、`git push`、`git checkout`、`git merge`、`git rebase`、`git stash`

**文件操作：** `rm`、`mv`、`cp`、`chmod`、`chown`、`mkdir`、`touch`

**构建、测试与包管理：** `cargo check`、`cargo clippy`、`cargo test`、`cargo tree`、`cargo metadata`、`cargo build`、`cargo run`、`npm test`、`npm install`、`npx`、`pip install`、`cargo install`。编译项目的命令会运行项目的构建脚本和宏，`cargo tree` 和 `cargo metadata` 也可能调用项目 cargo 配置中设置的 rustc 包装程序，因此和其他代码一样需要询问。

**通过选项写入：** `git diff --output`、`git archive`、创建或删除分支、标签和远程仓库、`npm version <x>`、`npm config get`/`set`、带 `e`、`w` 或 `W` 的 `sed` 脚本、`sort --compress-program`，以及 git 的 `--upload-pack`、`--receive-pack`、`--exec` 和 `grep -O`

**执行：** `ssh`、`curl`、`wget`、`python`、`node`、`env`、`eval`、`source`、`xargs`

不在只读列表中的命令都需要先询问。

### 管道命令

当命令通过管道或命令链（`|`、`&&`、`||`、`;`）连接时，分类器会检查每个部分。若所有部分都是只读的，则该命令被分类为只读。重定向、heredoc、命令替换、通配符、变量和 `..` 总是会让命令需要询问：

```bash
# 只读：ls 管道给 grep
ls -la | grep ".rs"

# 需要询问：重定向到文件
echo "hello" > output.txt
```

## 路径检查

在 bypass 以外的模式下，bash 工具在执行命令前通过 `check_bash_paths()` 进行路径校验：

- **路径 token 提取**：解析命令中的类路径 token（绝对路径、`..` 组件、`~` 展开、`--out=/path` 之类的选项值）。
- **重定向目标校验**：对照工作目录校验每个重定向目标（`<`、`>`、`>>`、`2>`、`&>`）。
- **目录切换**：跟踪 `cd`、`pushd` 和 `popd`，命令后续部分按新的目录检查。
- **边界强制**：拒绝任何路径 token 或重定向目标解析到工作目录之外的命令。

```bash
# 允许：项目内的相对路径
cat src/main.rs

# 阻止：工作目录外的绝对路径
cat /etc/passwd

# 阻止：工作目录外的重定向目标
echo "data" > /tmp/output.txt
```

:::caution
路径检查无法捕获通过 shell 变量或子 shell 构造的读取路径，也无法看到经解释器运行的脚本（`bash -c`、`python -c` 等）做了什么。Bypass 模式会完全跳过这项检查，因此 bash 命令可以访问你的用户能访问的任何文件。目前还没有操作系统级沙箱。
:::

## Git

git 命令以 `safe.bareRepository=explicit` 运行，因此 git 不会使用它走进某个目录时才发现的裸仓库（例如提交在项目里的裸仓库）。如果确实要在裸仓库里工作，请用 `git --git-dir=<路径>` 明确指定；该命令会先询问再运行。

## 示例

```json
{
  "command": "cargo check --workspace"
}
```

```json
{
  "command": "git diff --stat HEAD~5",
  "timeout": 30
}
```

```json
{
  "command": "python -m pytest tests/ -v",
  "timeout": 300
}
```

## 错误处理

- 以非零状态退出的命令会返回 stderr 输出以及退出码。
- 超过超时的命令会被终止并返回超时错误。
- 工作目录始终是项目根目录（或用 `--cwd` 指定的目录）。
