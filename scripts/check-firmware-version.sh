#!/usr/bin/env bash
set -euo pipefail

repo_root="${REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "$repo_root"

if [[ -n "${FIRMWARE_VERSION_BASE:-}" ]]; then
  base="$FIRMWARE_VERSION_BASE"
elif git rev-parse --verify --quiet origin/main >/dev/null; then
  base="origin/main"
else
  base="main"
fi

changed="$(git diff --name-only "$base..HEAD" -- || true)"

touched=0
while IFS= read -r f; do
  [[ -z "$f" ]] && continue
  case "$f" in
    firmware/src/*|firmware/Cargo.toml|firmware/sdkconfig.defaults|firmware/build.rs)
      touched=1
      break
      ;;
  esac
done <<< "$changed"

if [[ "$touched" -eq 0 ]]; then
  echo "FIRMWARE-VERSION OK: firmwareに変更なし"
  exit 0
fi

base_ver="$(git show "$base:firmware/Cargo.toml" 2>/dev/null | grep -E '^version *= *"' | head -n1 | sed -E 's/.*"([^"]+)".*/\1/')"
cur_ver="$(grep -E '^version *= *"' firmware/Cargo.toml | head -n1 | sed -E 's/.*"([^"]+)".*/\1/')"

if [[ -z "${base_ver:-}" || -z "${cur_ver:-}" ]]; then
  echo "FIRMWARE-VERSION FAIL: versionを取得できません(base=${base_ver:-missing} current=${cur_ver:-missing})" >&2
  exit 1
fi

if [[ "$base_ver" == "$cur_ver" ]]; then
  echo "FIRMWARE-VERSION FAIL: firmwareを変更したのにversionが上がっていません(base=${base_ver} current=${cur_ver})" >&2
  exit 1
fi

highest="$(printf '%s\n%s\n' "$base_ver" "$cur_ver" | LC_ALL=C sort -V | tail -n1)"
if [[ "$highest" == "$cur_ver" ]]; then
  echo "FIRMWARE-VERSION OK: ${base_ver} -> ${cur_ver}"
  exit 0
fi

echo "FIRMWARE-VERSION FAIL: versionが上がっていません(base=${base_ver} current=${cur_ver})" >&2
exit 1
