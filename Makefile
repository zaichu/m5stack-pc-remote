.PHONY: install install-hooks fmt fmt-check clippy test test-telegram-confirmation test-alexa-ws test-touch pytest-scripts print-shared-crates print-workspaces crate-list-check firmware-version-check agent-windows-build agent-check \
	firmware-build firmware-rust-src-fix firmware-nvs-image firmware-package ota-readiness-check \
	config-key-check agent-roles-check docs-consistency-check pr-issue-link-check secret-path-check secret-scan shell-syntax-check diff-check check git-pre-commit git-pre-push

install: install-hooks

install-hooks:
	bash ./scripts/install-git-hooks.sh

# Cargo workspace定義が無いため、host側でcargo実行するcrateの一覧をここ1か所に
# 持つ。shared/*へcrateを足したらこの変数へ1行足すだけで、fmt・clippy・test・
# CIキャッシュ・抜け検査のすべてに反映される。firmware/はXtensa toolchainが要る
# ため対象外。
SHARED_CRATES := alexa-command backlight battery battery-read calendar-update config-validation notify-stable ntp-sync online-state pc-remote-signing status-labels telegram-cursor toast-expiry wake-check

fmt:
	cargo fmt --manifest-path m5stack-pc-bridge/Cargo.toml
	cargo fmt --manifest-path cloudflare-worker/Cargo.toml
	cargo fmt --manifest-path firmware/Cargo.toml
	cargo fmt --manifest-path firmware/partition-defaults/Cargo.toml
	for c in $(SHARED_CRATES); do \
		cargo fmt --manifest-path shared/$$c/Cargo.toml || exit 1; \
	done

fmt-check:
	cargo fmt --manifest-path m5stack-pc-bridge/Cargo.toml --check
	cargo fmt --manifest-path cloudflare-worker/Cargo.toml --check
	cargo fmt --manifest-path firmware/Cargo.toml --check
	cargo fmt --manifest-path firmware/partition-defaults/Cargo.toml --check
	for c in $(SHARED_CRATES); do \
		cargo fmt --manifest-path shared/$$c/Cargo.toml --check || exit 1; \
	done

clippy:
	cargo clippy --manifest-path m5stack-pc-bridge/Cargo.toml --all-targets -- -D warnings
	cargo clippy --manifest-path cloudflare-worker/Cargo.toml --all-targets -- -D warnings
	# Workers 本体(entry.rs)は wasm32 でだけコンパイルされる。dev-dependencies は wasm32 に対応しないため lib のみ。
	cargo clippy --manifest-path cloudflare-worker/Cargo.toml --target wasm32-unknown-unknown -- -D warnings
	for c in $(SHARED_CRATES); do \
		cargo clippy --manifest-path shared/$$c/Cargo.toml --all-targets -- -D warnings || exit 1; \
	done

test: test-telegram-confirmation test-alexa-ws test-touch
	cargo test --manifest-path m5stack-pc-bridge/Cargo.toml
	cargo test --manifest-path cloudflare-worker/Cargo.toml
	# shared/*はfirmwareとbridgeが参照するpath依存crateで、bridge側の
	# cargo testでは走らないため、明示的に実行する必要がある。
	for c in $(SHARED_CRATES); do \
		cargo test --manifest-path shared/$$c/Cargo.toml || exit 1; \
	done

test-touch:
	@mkdir -p target
	rustc --edition=2024 --crate-type lib --crate-name wake_check shared/wake-check/src/lib.rs -o target/libwake_check.rlib
	rustc --edition=2024 --test firmware/src/touch.rs --extern wake_check=target/libwake_check.rlib -o target/touch-tests
	./target/touch-tests

test-alexa-ws:
	@mkdir -p target
	rustc --edition=2024 --test firmware/tests/alexa_ws.rs -o target/alexa-ws-tests
	./target/alexa-ws-tests

# pub(super) のスコープを保つため、ホスト用のテストでも子モジュールとして読み込む。
test-telegram-confirmation:
	@mkdir -p target
	printf '%s\n' '#[path = "firmware/src/telegram/bot/confirmation.rs"] mod confirmation;' | \
		rustc --edition=2024 --test - -o target/telegram-confirmation-tests
	./target/telegram-confirmation-tests

pytest-scripts:
	@if python3 -m pytest --version >/dev/null 2>&1; then \
		python3 -m pytest scripts/tests -q; \
	elif [ -n "$$CI" ]; then \
		echo "ERROR: CIでは pytest が必須です。" >&2; \
		exit 1; \
	else \
		echo "WARNING: pytest not found; skipping scripts/tests."; \
	fi

# CIのrust-cacheへ渡すworkspace一覧(CIがここから読む)。firmware/はCIに
# Xtensa toolchainが無くビルドされないため含めない。
print-workspaces:
	@echo "m5stack-pc-bridge"
	@echo "cloudflare-worker"
	@for c in $(SHARED_CRATES); do echo "shared/$$c"; done

print-shared-crates:
	@for c in $(SHARED_CRATES); do echo "$$c"; done

# SHARED_CRATESに無いshared/*があれば落とす。新規crateの追加漏れ検出用。
crate-list-check:
	bash ./scripts/check-crate-list.sh

# toolchainが無い開発端末では警告してskipするが、CI(CI=1)では必ず実行する。
# skipを成功扱いのままにすると、ローカルで通ったものがCIで初めて落ちる。
agent-windows-build:
	@if rustup target list --installed 2>/dev/null | grep -q '^x86_64-pc-windows-gnu$$' && command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then \
		cargo build --manifest-path m5stack-pc-bridge/Cargo.toml --release --target x86_64-pc-windows-gnu; \
	elif [ -n "$$CI" ]; then \
		echo "ERROR: CIでは x86_64-pc-windows-gnu target / mingw-w64 が必須です。" >&2; \
		exit 1; \
	else \
		echo "WARNING: x86_64-pc-windows-gnu target / mingw-w64 not found; skipping m5stack-pc-bridge Windows cross-build."; \
	fi

agent-check: fmt-check clippy test agent-windows-build

# Rust firmware。espupのXtensa Rust toolchainとローカルconfig.tomlが必要。
# どちらかが無い環境では警告だけ出してskipする。
firmware-build:
	bash ./scripts/build-firmware.sh

firmware-rust-src-fix:
	bash ./scripts/fix-esp-rust-src.sh

firmware-nvs-image:
	python3 ./scripts/provision-firmware-nvs.py

# OTA配信用のアプリイメージを firmware/dist/ へ生成する。firmware-build が作るのは
# ELFだけで、bridgeが配信する firmware.bin は別途この変換が要る。
# `check` へは入れない(espflashが必須で、OTA配信を行う端末でだけ使うため)。
firmware-package:
	bash ./scripts/package-firmware.sh

# OTA前の readiness check。実機作業を行う端末でだけ意味があるため、
# `check` へは入れない(CI等のconfigが無い環境では警告してskipする)。
ota-readiness-check:
	bash ./scripts/check-ota-readiness.sh

config-key-check:
	python3 ./scripts/config_keys.py check

# 役割の割り当てが docs/agent-roles.md の外へ複製されていないか検査する。
# 担当が頻繁に変わるため、複製があると片方だけ古くなって実態とずれる。
agent-roles-check:
	bash ./scripts/check-agent-roles.sh

# ドキュメントの記述が実装と食い違っていないか検査する。
# NVS sizeのように、誤ったまま手順を実行すると実機を壊す記述があるため、
# 人手のレビューではなくCIで止める。
docs-consistency-check:
	bash ./scripts/check-docs-consistency.sh

firmware-version-check:
	bash ./scripts/check-firmware-version.sh

pr-issue-link-check:
	bash ./scripts/check-pr-issue-link.sh

secret-path-check:
	bash ./scripts/check-staged-secret-paths.sh

secret-scan:
	bash ./scripts/scan-secrets.sh

diff-check:
	git diff --check

# scripts配下のbash構文チェック。verify SKILL.mdが `make check` と並べて
# 挙げているのに `check` へ入っておらず、ローカルで通してもCIの別ステップで
# 落ちることがあった。同じ内容をここへ含めて一致させる。
shell-syntax-check:
	bash -n scripts/*.sh
	@if command -v shellcheck >/dev/null 2>&1; then \
		shellcheck scripts/*.sh; \
	elif [ -n "$$CI" ]; then \
		echo "ERROR: CIでは shellcheck が必須です。" >&2; \
		exit 1; \
	else \
		echo "WARNING: shellcheck not found; skipping lint (bash -n only)."; \
	fi

check: diff-check secret-path-check secret-scan config-key-check crate-list-check agent-roles-check docs-consistency-check firmware-version-check shell-syntax-check agent-check pytest-scripts firmware-build

git-pre-commit: fmt-check secret-path-check diff-check

git-pre-push: check pr-issue-link-check
