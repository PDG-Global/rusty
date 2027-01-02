# Security

## Reporting a vulnerability

Please don't report security problems in public issues, pull requests or discussions.

Use GitHub's private vulnerability reporting instead: open the repository's **Security** tab and choose **Report a vulnerability**. Only the maintainers can see the report, and we can talk it through with you there until a fix is released.

It helps to include:

- what an attacker can do, and what they need first (for example, a malicious repository the user opens, or a model response);
- the Rusty version (`rusty --version`) and your operating system;
- steps or a small example that shows the problem.

## Supported versions

Fixes go into the latest release. Please check that the problem still happens there before reporting.

## What Rusty does and doesn't protect

Rusty runs tools with your user's permissions. The permission modes and approval prompts check what the model does. They are not a sandbox:

- The file tools refuse paths outside the working directory and always ask before writing protected files, such as credentials, shell start-up files and files that run code in a repository.
- Bash commands are classified and, outside bypass mode, asked about before anything that changes state runs. Once approved, a command runs with your permissions.
- There is no OS-level sandbox yet. Use bypass mode only in a disposable environment.

API keys are only sent to the endpoint they were saved for. See "Where requests and keys go" in the [README](README.md).
