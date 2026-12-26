---
name: design-implementation-handoff
description: Use when handing a task between agents in m5stack-pc-remote, in either direction, or when reviewing what another agent produced.
---

# Design / Implementation Handoff

担当と起動方法、実機固有の注意点は `docs/agent-roles.md` を参照します。
依頼と受け取りは共通の `agent-config/skills/agent-delegation/SKILL.md` に従います。

## 逆レビュー

設計エージェントや統合エージェントが実質的な差分(コード、テスト、スクリプト、
ドキュメント)を直接書いた場合も、merge前に**実装した本人以外**のレビューを通します。
それができない場合は、試行結果と残リスクをPR本文に書きます。

## worktree を使う

リポジトリの親の `.worktrees/` に専用の作業場所を用意します。手順は `.claude/skills/parallel-agent-coordination/SKILL.md` を参照します。
