---
name: verify
description: Run m5stack-pc-remote quality gates before reporting completion, preparing a commit, or opening a PR.
---

# Verify

## フル品質ゲート

`make check` を実行します。検査項目の正本は `Makefile` の `check` ターゲットです。

- ローカルでは gitleaks がなければ既知パターンで検査し、shellcheck、pytest、Windows 用 Rust ターゲット（`x86_64-pc-windows-gnu`）や mingw-w64 がなければ警告して該当する検査をスキップします。検査漏れを防ぐため、CI ではいずれも必須です。
- `make firmware-build` は cargo、esp toolchain、ldproxy、`firmware/config.toml` のいずれかがなければ CI でも警告してビルドをスキップします。実機作業前には環境を整え、`firmware/` で `cargo +esp build --release --target xtensa-esp32-espidf` を必ず実行してください。

## secret パターン検査

```bash
bash scripts/scan-secrets.sh
```

実Wi-Fiパスワード、実PC MACアドレス、HMAC secret、Windows認証情報を出力やdocsへ残さないでください。
Rust firmwareではsecretをRustソース(`firmware/src/`)へ直接書かず、Git管理外の `firmware/config.toml` を使ってください。旧 `firmware/src/config.rs` / `firmware/src/_config.rs` はビルドログ漏えい防止のため禁止です。
