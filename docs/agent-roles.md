# エージェント役割の割り当て

このリポジトリ固有の割り当てはここで管理します。共通規則は `agent-config/common/AGENTS.md` を優先します。

`scripts/check-agent-roles.sh` が、このファイル以外に割り当てが書かれていないかを
検査します(`make check` に含まれます)。他所へ割り当てを書くと CI が落ちます。
過去に CLAUDE.md・AGENTS.md・docs/architecture.md の3か所へ割り当てが複製され、
片方だけ古くなって実態とずれたため、この検査を入れました。

## 役割

役割名は固定です。担当が変わっても呼び方は変えません。

| 役割 | 責務 |
|---|---|
| 実装エージェント | 実装、テスト、ドキュメント更新、明示パスでの staging、作業branchへのpush、PR作成 |
| 設計エージェント | 技術選定、認証方式、外部操作経路、Windowsサービス化方針の決定とレビュー |
| 統合エージェント | 実装のレビュー、PRのmerge判断とmerge実行、Issueの優先順位付け、エージェント間の作業分割 |

設計と統合は同じエージェントが兼ねてよいですが、**実装エージェントは自分の実装を
自分で承認しません**。実装した本人以外がレビューと merge 判断を持ちます。

## 現在の割り当て

| 役割 | 担当 |
|---|---|
| 実装エージェント | `agent-config/skills/agent-delegation/SKILL.md` のモデル優先順に従って選定 |
| 設計エージェント | Claude Code |
| 統合エージェント | ユーザーから直接依頼を受けたエージェント |

実装環境でネットワークを使えない場合は、統合エージェントが push と PR 作成を引き継ぎます。

## 起動コマンド

他のエージェントへ作業を渡すときに使います。担当が変わったらここも書き換えます。

OpenCode:

```bash
bash scripts/run-agent.sh \
  --model <model> \
  --dir <worktree> \
  --prompt-file <file>
```

`--model` を省略すると `scripts/run-agent.sh` は起動前に終了コード 64 で停止します。

`opencode run` を直接叩かず、必ずこのラッパーを通してください。素の `opencode run` は
タイムアウトを持たず、上流のレート制限で再試行が固まると**無限に待ちます**。
`run-agent.sh` はログが伸びなくなったことを検知して数分で打ち切り、原因のエラー行を
表示します。終了コード 2 が「停止検知による打ち切り」です。

### 大きな作業は1回のプロンプトへ詰め込まない

`--continue` でターンを分け、**対話的に進めてください。**

```bash
# 1ターン目: 調査と方針だけ
bash scripts/run-agent.sh --model <model> --dir <worktree> --prompt-file step1.md
# 内容を確認してから
# 2ターン目以降: 実装 → テスト → 検証、と刻む
bash scripts/run-agent.sh --model <model> --dir <worktree> --prompt-file step2.md --continue
```

一括で渡すと、エージェント内部のループが長くなり(実測で `step=60` まで到達)、
リクエストが肥大して上流のレート制限を踏みやすくなります。

刻む利点は他にもあります。

- **途中経過が見える。** 一括だと完了まで出力が一切返らない(実際に5時間ゼロだった)
- **途中で軌道修正できる。** 方針が違ったときに、終わってから300行を読み直さずに済む
- **ハングしても1ターン分しか失わない**

### 並列で走らせすぎない

**同時に走らせるのは1本まで**にしてください。2026-09-05 に3本を並列で回したところ、
プロバイダのレート制限(`rate_limit_exceeded`、ログに185回)を誘発し、
2本が5時間ハングして成果0で終わりました。速く終わらせるつもりが逆効果になります。

### 進捗の確認

「プロセスが生きている」と「進んでいる」は別です。上の事故では `ps` 上は正常に見え、
CPUも少し使っていました。確認するのは次の3つです。

- `~/.local/share/opencode/log/opencode.log` の更新時刻
- worktree のファイル変更 (`git status --short`)
- CPU時間 (`ps -o etime,time`) — 経過時間に対して極端に小さければ待機している

Codex CLI:

```bash
codex exec -s read-only --skip-git-repo-check -o <file> "<request>" < /dev/null
```

Codex CLI(実装を任せるとき。作業はworktreeで行い、`-C` で指定する):

```bash
codex exec -s workspace-write --skip-git-repo-check -C <worktree> \
  -o <最終報告の出力先> "$(cat <prompt-file>)" < /dev/null
```

疎通確認は `-s read-only` で1行だけ投げて、返るかを見る(OpenCodeと同じ)。

Claude Code:

```bash
claude -p "<request>" --permission-mode acceptEdits --allowedTools Bash Edit Write Read Glob Grep
```

## Issueの振り分けの補助(Jev)

`scripts/triage-issue.sh <issue番号>` が、Issueの規模・リスク・担当候補・実機確認の要否を
Jev(TypeSafe AIのSystem One Model)で判定する。**結果は提案で、決定ではない。**

```bash
export TYPESAFE_API_KEY=<TypeSafe AIのAPIキー>   # ~/.bashrc などに置く。Gitへ入れない
bash scripts/triage-issue.sh 196
```

- 確信度が0.5未満の項目があるときは警告が出る。**モデルが迷っている合図**なので人間が判断する。
- `TYPESAFE_API_KEY` 未設定・API障害・想定外の応答では終了コード2で終わり、**他の作業には影響しない**。
- 送るのはIssueのタイトルと本文だけ。secretや家庭内の情報は送らない。
- **firmware / m5stack-pc-bridge には組み込まない**(Issue #196)。ESP32はTLSを同時1本しか張れず
  (Issue #127)、ハンドシェイクだけで3.1秒かかる(Issue #163)。電源操作を外部クラウドに依存させない。
- 外部依存のため `make check` には入れない。

## 依頼・受け取り時の注意点

共通手順は `agent-config/skills/agent-delegation/SKILL.md` に従います。

- 並行作業では `Makefile` などの共有ファイルの担当を分けます。以前、同じ検査が `bash-n-check` と `shell-syntax-check` の両方に実装されました。
- ESP32 では mbedTLS のヒープ制約で TLS 接続を同時に 1 本しか張れません。過去に HTTP の bridge 接続にもこの制約があると誤って伝え、その説明がコードに残ったため、対象の通信方式を確認してから依頼します。
- 変更の報告と実装が食い違った例があるため、差分で認証と秘密情報の扱い、テストへの実ネットワークや実電源操作の混入、設定変更に伴う文書の更新漏れを確認します。
