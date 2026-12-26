---
name: pr-workflow
description: Use when preparing, reviewing, merging, or cleaning up an m5stack-pc-remote task branch/PR.
---

# PR Workflow

## Branch Rules

- mainへ直接pushしない。
- 作業branchは短命にする。
- unrelated changesを混ぜない。
- 新規ブランチ名は `{type}/{issue-number}-{slug}` とし、Issue 番号を必ず含める（例: `refactor/91-bridge-config-validation`）。
- 既存 PR のブランチ名に番号がない場合は、改名すると PR が閉じるため、名前は変えず本文に Issue 番号を書く（`scripts/check-pr-issue-link.sh` 参照）。
- PR本文は日本語で、概要、変更内容、検証、残リスクを書く。
- リポジトリの親の `.worktrees/` にタスク専用の worktree を用意する。共有チェックアウトでの禁止操作と手順は `.claude/skills/parallel-agent-coordination/SKILL.md` を参照。

## Issue Close Keywords

- PR本文の先頭に、mergeだけで受入条件をすべて満たす場合は `Closes #N`、実機確認やWindowsサービス登録、外部操作のライブ確認などが残る場合は `Refs #N` を書く。
- `make git-pre-push` は `make check` に加え、`scripts/check-pr-issue-link.sh` でコミットまたはPR本文のIssue参照を検査する。単独の `make check`、CI、`--no-verify` でのpushではこの検査は走らない。
- CI では detached HEAD からブランチ名を取得できず、認証済みの `gh` がなければ PR 本文も照合できないため、誤検出を避けている。

## Issue の明示的マーキング（競合防止）

- 着手時に `gh issue edit N --add-assignee @me` と `gh issue comment N --body "着手します PR #xx"` を必ず実行し、誰がどの Issue を担当しているかを可視化する。
- ブランチと Issue は 1:1 で対応させ、別 Issue の差分を混ぜない。並行する Claude Code との競合は、ブランチ名と Assignee で検出する。

## 設計エージェントが書いたDiff

設計エージェント(現在の割り当ては `.claude/skills/design-implementation-handoff/SKILL.md` を参照)が実質的な差分を直接書いた場合、merge前に同スキルの逆レビューを行います。実装エージェントが使えない場合は、PR本文に試行結果と残リスクを書きます。
