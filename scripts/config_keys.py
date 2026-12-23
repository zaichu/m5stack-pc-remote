#!/usr/bin/env python3
"""firmware設定キー対応の導出と整合性チェック。

正本は `firmware/config_keys.toml`。build.rs と provisionスクリプトがこれを読み、
config.toml key <-> 生成const <-> NVS key の対応を共有する。
整数keyの型(`int_ty`)と意味上の有効範囲(`range`)も同じ定義に従い、
範囲の定数値は `shared/config-validation/src/lib.rs` が正本(#228)。
扱うのはキー名と範囲の定数だけで、設定値(secret)には一切触れない。
"""

from __future__ import annotations

import re
import sys
from dataclasses import dataclass
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    import tomli as tomllib  # type: ignore[no-redef]

REPO_ROOT = Path(__file__).resolve().parents[1]
FIRMWARE_DIR = REPO_ROOT / "firmware"

_CONFIG_KEYS_TOML = FIRMWARE_DIR / "config_keys.toml"
_README_MD = FIRMWARE_DIR / "README.md"
_VALIDATION_RS = REPO_ROOT / "shared" / "config-validation" / "src" / "lib.rs"


@dataclass(frozen=True)
class ConfigKey:
    toml_key: str
    toml_alias: str | None
    const_name: str
    nvs_keys: tuple[str, ...]  # 1つ目が正本、2つ目以降は移行互換の旧NVS key
    optional: bool  # config_keys.toml で default を持つ任意key
    int_ty: str | None  # IntTy 名。text key は None
    int_range: tuple[int, int] | None  # range を解決した値


# build.rs の IntTy が生成する定数の型範囲。TOMLの整数はi64でしか表せないため、
# u64 の上限は i64::MAX(build.rs の IntTy::max_value と同じ扱い)。
INT_TY_BOUNDS: dict[str, tuple[int, int]] = {
    "U8": (0, 0xFF),
    "U16": (0, 0xFFFF),
    "U32": (0, 0xFFFFFFFF),
    "U64": (0, (1 << 63) - 1),
    "I64": (-(1 << 63), (1 << 63) - 1),
}


def parse_int_consts(text: str) -> dict[str, int]:
    """`pub const NAME: <整数型> = <値>;` を 名前->値 へ取り出す。"""
    return {
        name: int(value)
        for name, value in re.findall(
            r"pub const (\w+): (?:i64|u8|u16|u32|u64|usize) = (-?\d+);", text
        )
    }


def _resolve_range_bound(arg: str, int_consts: dict[str, int]) -> int:
    """`.range()` の片側を整数へ解決する。対応するのは整数リテラル、
    `config_validation::NAME`、`u16::MAX` 等の組み込み限界(`as i64` キャストは外す)。"""
    arg = re.sub(r"\s+as\s+i64$", "", arg.strip())
    if re.fullmatch(r"-?\d+", arg):
        return int(arg)
    if match := re.fullmatch(r"config_validation::(\w+)", arg):
        name = match.group(1)
        if name not in int_consts:
            raise ValueError(f"`{name}` が lib.rs にありません")
        return int_consts[name]
    if match := re.fullmatch(r"(u8|u16|u32|u64|i64)::(MIN|MAX)", arg):
        bounds = INT_TY_BOUNDS[match.group(1).upper()]
        return bounds[0] if match.group(2) == "MIN" else bounds[1]
    raise ValueError(f"解釈できない `range` 引数です: {arg!r}")


def _resolve_range(range_args: list[str], int_consts: dict[str, int]) -> tuple[int, int]:
    if len(range_args) != 2:
        raise ValueError(f"`range` の引数が2つではありません: {range_args!r}")
    return (
        _resolve_range_bound(range_args[0], int_consts),
        _resolve_range_bound(range_args[1], int_consts),
    )


def derive_mappings(
    firmware_dir: Path | None = None, validation_rs: Path | None = None
) -> tuple[ConfigKey, ...]:
    """`config_keys.toml` から設定キー対応を導出する。不正な定義は例外にする。"""
    firmware_dir = firmware_dir or FIRMWARE_DIR
    keys_path = firmware_dir / "config_keys.toml"
    try:
        data = tomllib.loads(keys_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise ValueError(f"{keys_path} を読み込めません: {e}") from e
    entries = data.get("keys")
    if not isinstance(entries, list) or not entries:
        raise ValueError("config_keys.toml に `keys` 配列がありません")
    int_consts = parse_int_consts(
        (validation_rs or _VALIDATION_RS).read_text(encoding="utf-8")
    )

    derived = []
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            raise ValueError(f"config_keys.toml の keys[{index}] はテーブルではありません")
        toml_key = entry.get("toml_key")
        const_name = entry.get("const_name")
        if not isinstance(toml_key, str) or not toml_key:
            raise ValueError(f"config_keys.toml の keys[{index}] に toml_key がありません")
        if not isinstance(const_name, str) or not const_name:
            raise ValueError(f"config_keys.toml の `{toml_key}` に const_name がありません")
        alias = entry.get("alias")
        if alias is not None and not isinstance(alias, str):
            raise ValueError(f"config_keys.toml の `{toml_key}` alias は文字列で指定してください")
        nvs_keys = entry.get("nvs_keys")
        if (
            not isinstance(nvs_keys, list)
            or not nvs_keys
            or not all(isinstance(k, str) and k for k in nvs_keys)
        ):
            raise ValueError(
                f"config_keys.toml の `{toml_key}` nvs_keys は1つ以上の文字列で指定してください"
            )
        int_ty = entry.get("int_ty")
        if int_ty is not None and (not isinstance(int_ty, str) or int_ty not in INT_TY_BOUNDS):
            raise ValueError(f"config_keys.toml の `{toml_key}` の int_ty `{int_ty}` は未対応です")
        range_expr = entry.get("range")
        int_range = None
        if range_expr is not None:
            if int_ty is None:
                raise ValueError(
                    f"config_keys.toml の 文字列key `{toml_key}` に range は指定できません"
                )
            if (
                not isinstance(range_expr, list)
                or len(range_expr) != 2
                or not all(isinstance(v, str) for v in range_expr)
            ):
                raise ValueError(
                    f"config_keys.toml の `{toml_key}` range は2要素の文字列配列で指定してください"
                )
            try:
                int_range = _resolve_range(range_expr, int_consts)
            except ValueError as e:
                raise ValueError(
                    f"config_keys.toml の `{toml_key}` の range を解決できません: {e}"
                ) from e
        default_present = "default" in entry
        if int_ty is None:
            if default_present and not isinstance(entry["default"], str):
                raise ValueError(
                    f"config_keys.toml の `{toml_key}` default は文字列で指定してください"
                )
        elif default_present and type(entry["default"]) is not int:
            raise ValueError(
                f"config_keys.toml の `{toml_key}` default は整数で指定してください"
            )
        derived.append(
            ConfigKey(
                toml_key=entry["toml_key"],
                toml_alias=alias,
                const_name=const_name,
                nvs_keys=tuple(nvs_keys),
                optional=default_present,
                int_ty=int_ty,
                int_range=int_range,
            )
        )
    return tuple(derived)


def parse_readme_table(text: str) -> set[tuple[str, str]]:
    """READMEの「対応するNVS key」表から (nvs_key, toml_key) の組を抽出する。"""
    match = re.search(r"対応するNVS key:\n(.*?)(?:\n\n)", text, re.DOTALL)
    if match is None:
        raise ValueError("READMEに「対応するNVS key」表が見つかりません")
    pairs = set()
    for nvs_key, toml_key in re.findall(r"^\|\s*`([^`]+)`\s*\|\s*`([^`]+)`\s*\|", match.group(1), re.MULTILINE):
        pairs.add((nvs_key, toml_key))
    return pairs


def check(firmware_dir: Path | None = None) -> list[str]:
    """導出 mappings と README表の差分を指摘列で返す。秘密値には触れない。"""
    firmware_dir = firmware_dir or FIRMWARE_DIR
    problems = []
    try:
        mappings = derive_mappings(firmware_dir)
    except ValueError as e:
        return [str(e)]

    expected = {(key.nvs_keys[0], key.toml_key) for key in mappings}
    try:
        listed = parse_readme_table((firmware_dir / "README.md").read_text(encoding="utf-8"))
    except ValueError as e:
        return [str(e)]

    for nvs_key, toml_key in sorted(expected - listed):
        problems.append(f"README表に無い: NVS `{nvs_key}` <- config `{toml_key}`")
    for nvs_key, toml_key in sorted(listed - expected):
        problems.append(f"README表にあって源码に無い: NVS `{nvs_key}` <- config `{toml_key}`")
    return problems


def main(argv: list[str]) -> int:
    if argv and argv[0] == "check":
        problems = check()
        if problems:
            print("config key整合性チェック失敗:", file=sys.stderr)
            for problem in problems:
                print(f"  - {problem}", file=sys.stderr)
            return 1
        print(f"config key整合性OK ({len(derive_mappings())} keys)")
        return 0
    if argv and argv[0] == "list":
        for key in derive_mappings():
            legacy = ",".join(key.nvs_keys[1:]) or "-"
            print(f"{key.toml_key}\t{key.const_name}\t{key.nvs_keys[0]}\t{legacy}\t{'optional' if key.optional else 'required'}")
        return 0
    print("usage: config_keys.py [check|list]", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
