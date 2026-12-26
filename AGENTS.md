# AGENTS.md

このリポジトリを将来変更するエージェント向けのルールです。

- 目的は M5Stack Core2 for AWS を常時稼働させ、自宅LAN上の Windows 11 Pro デスクトップPCの電源管理専用端末にすること。
- 実装はフェーズごとに動作確認できる状態を維持する。最初の正本は `Wi-Fi接続 -> Wake-on-LAN -> STATUS`。
- M5Stack firmware は `firmware/` のRust実装のみとする。旧C++/Arduino/M5Unified版は実運用検証を経て削除済み(#24)。
- Windows側は `m5stack-pc-bridge/` に閉じる。Rustで単一バイナリ配布できる構成を維持する。
- 外部スマートフォン操作は直接 m5stack-pc-bridge へ到達させない。ルーターVPNを前提にできない環境では `Smartphone -> Telegram Bot API -> M5Stack -> Windows PC` を基本経路にする。
- 外部操作経路はコストゼロを絶対条件にする（詳細は `docs/cost.md`）。
- m5stack-pc-bridge の管理ポートをインターネットへ直接公開しない。
- `REBOOT` / `SHUTDOWN` は HMAC-SHA256、timestamp、nonceで認証する。認証を弱めたり、LAN内だからという理由で無認証APIを追加しない。
- 秘密鍵、Wi-Fiパスワード、PCの実MACアドレス、実LAN構成はGitへ入れない。
- `m5stack-pc-bridge/config.toml` はローカル専用で、テンプレートだけをGit管理する。
- `firmware/config.toml` はローカル専用にし、テンプレート(`config.example.toml`)だけをGit管理する。secretをRustソース(`src/`配下)へ直接 `pub const` として書かない。コンパイラの unused警告がソース行を出力してビルドログへ秘密情報が漏れる事故があったため、`build.rs` がビルド時に `config.toml` を読み込む方式にしている。Rust firmwareは起動時にESP-IDF NVSの `m5remote` namespaceを先に読み、未設定ならビルド時configへfallbackする。
- 設定を追加したら、対応する `*.example.*`、README、関連docsを同じ変更で更新する。
- テストで実ネットワーク、実PCのshutdown/reboot、実Wi-Fi認証情報を使わない。Agentの認証や設定処理は純粋関数またはループバックでテストする。
- firmwareの実機動作確認結果は、対応するGitHub IssueまたはPRに日時と確認範囲を明記して残す。`HANDOFF.md`は変わりにくい恒久構成のみを書き、日時付きの実装履歴は書かない。
- ソースコードの識別子は英語、コメントとドキュメントは日本語または英語のどちらでもよいが、ユーザー向け説明は日本語を優先する。
- `.githooks/` はローカルでの検査の入口。検査項目は `Makefile` を正本とし、実行手順は `.claude/skills/verify/SKILL.md` を参照する。
- `git add .` / `git add -A` は使わない。stageは明示パス指定または `git add -p` にする。
- firmwareの版を上げるPRをマージしたら、`make firmware-build` と `make firmware-package` で `firmware/dist/` を更新し、Windows PCの `%ProgramData%\m5stack-pc-bridge\` へ `firmware.bin` と `firmware.version` を配置して `make ota-readiness-check` が通るまでをリリース完了とする。bridgeへの配置はWindows PC上の作業のため、エージェントが実行できない場合はユーザーへ依頼する。
- mainへ直接pushしない。短期作業branchとPRを使う。新規ブランチ名は `{type}/{issue-number}-{slug}` とし、Issue には着手時に Assignee と「着手します PR #xx」コメントで明示的に紐付ける。PR本文の先頭に、完了なら `Closes #N`、部分対応なら `Refs #N` を書く。
- 実装を担当しないエージェントが設計・レビュー・リリース判断を担当する運用を標準とする。**誰がどの役割かは `docs/agent-roles.md` が唯一の正本**で、ここには書かない(複製すると片方だけ古くなる)。
- 設計エージェントがコード、テスト、スクリプト、ドキュメントを直接書いた場合は、PR作成前または作成後に実装した本人以外へ逆レビューを依頼する。できない場合は理由と残リスクをPR本文に書く。
- 複数のAIエージェントが同時にこのリポジトリで作業し得る。着手前のIssue確認・宣言、共有working directoryでのgit操作の扱いは `.claude/skills/parallel-agent-coordination/SKILL.md` を正本にする。
