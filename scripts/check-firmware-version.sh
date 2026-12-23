#!/usr/bin/env bash
set -euo pipefail

mapfile -t inputs < "$(dirname "${BASH_SOURCE[0]}")/firmware-inputs.txt"
repo_root="${REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
cd "$repo_root"

if [[ -n "${FIRMWARE_VERSION_BASE:-}" ]]; then
  base="$FIRMWARE_VERSION_BASE"
elif git rev-parse --verify --quiet origin/main >/dev/null; then
  base="origin/main"
else
  base="main"
fi

# gitにパス指定で絞って差分の有無だけを見る。--name-onlyの出力を
# 自前で照合するとcore.quotePathの既定(true)で非ASCII名が引用符付きに
# なり、すり抜ける。
if git --glob-pathspecs diff --quiet "$base" HEAD -- "${inputs[@]}"; then
  echo "FIRMWARE-VERSION OK: firmwareに変更なし"
  exit 0
fi

base_ver="$(git show "$base:firmware/Cargo.toml" 2>/dev/null | grep -E '^version *= *"' | head -n1 | sed -E 's/.*"([^"]+)".*/\1/')"
cur_ver="$(grep -E '^version *= *"' firmware/Cargo.toml | head -n1 | sed -E 's/.*"([^"]+)".*/\1/')"

if [[ -z "${base_ver:-}" || -z "${cur_ver:-}" ]]; then
  echo "FIRMWARE-VERSION FAIL: versionを取得できません(base=${base_ver:-missing} current=${cur_ver:-missing})" >&2
  exit 1
fi

is_semver() {
  [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]]
}

# Bashの整数は64bitのため大きな識別子で折り返す。整数へ変換せず、
# 桁数→辞書順で数値を比べる。
num_gt() {
  local LC_ALL=C
  local a="$1" b="$2"
  while [[ "$a" == 0?* ]]; do a="${a#0}"; done
  while [[ "$b" == 0?* ]]; do b="${b#0}"; done
  if (( ${#a} > ${#b} )); then return 0; fi
  if (( ${#a} < ${#b} )); then return 1; fi
  if [[ "$a" > "$b" ]]; then return 0; fi
  return 1
}

# sort -VはSemVerの優先順位とずれる(-rc.1を通す等)ため自前で比較する。
semver_gt() {
  local LC_ALL=C
  local a="${1%%+*}" b="${2%%+*}"
  local a_pre="" b_pre=""
  if [[ "$a" == *-* ]]; then a_pre="${a#*-}"; a="${a%%-*}"; fi
  if [[ "$b" == *-* ]]; then b_pre="${b#*-}"; b="${b%%-*}"; fi
  local IFS=.
  local -a a_core b_core
  read -ra a_core <<< "$a"
  read -ra b_core <<< "$b"
  local i av bv
  for i in 0 1 2; do
    av="${a_core[i]:-0}"
    bv="${b_core[i]:-0}"
    if num_gt "$av" "$bv"; then return 0; fi
    if num_gt "$bv" "$av"; then return 1; fi
  done
  if [[ -z "$a_pre" && -z "$b_pre" ]]; then return 1; fi
  if [[ -z "$a_pre" ]]; then return 0; fi
  if [[ -z "$b_pre" ]]; then return 1; fi
  local -a a_ids b_ids
  read -ra a_ids <<< "$a_pre"
  read -ra b_ids <<< "$b_pre"
  local len="${#a_ids[@]}" k ai bi
  (( "${#b_ids[@]}" > len )) && len="${#b_ids[@]}"
  for (( k = 0; k < len; k++ )); do
    ai="${a_ids[k]:-}"
    bi="${b_ids[k]:-}"
    if [[ -z "$ai" ]]; then return 1; fi
    if [[ -z "$bi" ]]; then return 0; fi
    if [[ "$ai" =~ ^[0-9]+$ && "$bi" =~ ^[0-9]+$ ]]; then
      if num_gt "$ai" "$bi"; then return 0; fi
      if num_gt "$bi" "$ai"; then return 1; fi
    elif [[ "$ai" =~ ^[0-9]+$ ]]; then
      return 1
    elif [[ "$bi" =~ ^[0-9]+$ ]]; then
      return 0
    elif [[ "$ai" > "$bi" ]]; then
      return 0
    elif [[ "$ai" < "$bi" ]]; then
      return 1
    fi
  done
  return 1
}

if ! is_semver "$base_ver" || ! is_semver "$cur_ver"; then
  echo "FIRMWARE-VERSION FAIL: SemVerとして読めません(base=${base_ver} current=${cur_ver})" >&2
  exit 1
fi

if semver_gt "$cur_ver" "$base_ver"; then
  echo "FIRMWARE-VERSION OK: ${base_ver} -> ${cur_ver}"
  exit 0
fi

echo "FIRMWARE-VERSION FAIL: versionが上がっていません(base=${base_ver} current=${cur_ver})" >&2
exit 1
