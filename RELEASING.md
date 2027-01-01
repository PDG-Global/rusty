# Releasing Rusty

A release is a version bump in the workspace, a release-branch pull request,
a tag, and a published build — in that order. This mirrors the v0.3.1 flow
(release branch `release/v0.3.1`, merged as PR #18).

## Before the bump

1. `main` is green: `cargo check --workspace` and `cargo test --workspace`
   pass on the pinned toolchain (`rust-toolchain.toml`).
2. No open pull request changes the version or the release notes.
3. Write the release notes: what changed, what is fixed, and what is known
   to be missing. Keep them accurate — do not claim features that are not
   in the tree.

## Cut the release

1. Branch from `main` as `release/vX.Y.Z`.
2. Bump `version` in the `[workspace.package]` table of the root
   `Cargo.toml` to `X.Y.Z`. All crates inherit it via
   `version.workspace = true`; the CLI reports it with clap's `version`
   attribute, so no other version strings need editing.
3. Commit the bump, push the branch, and open a pull request into `main`
   for review.
4. After the pull request merges, create an annotated tag on the merge
   commit: `git tag -a vX.Y.Z -m "vX.Y.Z"` and push the tag.
5. Build and publish from the tag, and verify the published artifact
   reports the new version (`rusty --version`). Publish a SHA-256 checksum
   for each build artifact alongside it.

## Hygiene

- Keep release notes, commit messages and pull request text free of
  internal names, hosts, addresses and other non-public details. This is a
  public repository.
- A release only ships code that has passed review on the pull request
  that merged it. Do not tag unmerged work.
