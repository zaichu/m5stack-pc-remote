# Architecture

## 現在の構成

```text
M5Stack Core2 for AWS
  ├─ Wi-Fi STA
  ├─ WOL packet sender
  ├─ TCP connect status checker
  ├─ Touch display UI
  └─ Telegram Bot API long polling

Windows 11 Pro Desktop
  ├─ BIOS/UEFI Wake-on-LAN
  ├─ NIC Wake-on-LAN
  └─ Rust m5stack-pc-bridge
```

M5Stack firmwareは `firmware/` のRust実装です。Wi-Fi / WOL / STATUS / UI / REBOOT / SHUTDOWN / Telegram経由操作まで実機確認済みです。

## 外部操作

```text
Smartphone
  ↓ Telegram app
Telegram Bot API
  ↓ outbound HTTPS long polling
M5Stack Core2
  ↓ WOL / authenticated LAN request
Windows PC
```

m5stack-pc-bridgeはLAN内限定です。外部公開が必要な場合でも、m5stack-pc-bridgeの管理ポートは直接公開せず、M5Stackが外向きHTTPSで取得したコマンドだけを実行します。

詳細設計は [External Access Design](external-access.md) を正本にします。コスト方針は [Cost Policy](cost.md) を参照。Telegram Bot APIのlong polling方式を採用しています。

## 用語

- **PC STATUS (TCP probe)**: M5Stack が `{pc_ip_address}:{pc_status_port}`(読み出し時に組み立て)へ TCP connect probe して判定する PC の電源状態。`firmware/src/net.rs` の `check_pc_online` / `probe` が正本（行番号は変わるためシンボルで参照）。
- **Bridge health `/status`**: `m5stack-pc-bridge` プロセス自体のヘルスチェック（未認証、電源状態とは無関係）。`m5stack-pc-bridge/src/server.rs` の `/status` route 定義が正本（行番号は変わるためシンボルで参照）。

## 境界

- `firmware/`: M5Stack実機で動くRust firmware
- `m5stack-pc-bridge/`: Windows上で常駐するRust Windows Service
- `docs/`: 設計、セキュリティ
- `docs/agent-roles.md`: 誰がどの役割(実装/設計/統合)を持つかの唯一の正本
- `.claude/skills/`: プロジェクト固有の運用手順。Issue管理は `agent-config/skills/issue-task-lifecycle/SKILL.md` の共通配布版を参照
