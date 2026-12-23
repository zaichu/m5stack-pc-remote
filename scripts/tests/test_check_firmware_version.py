import os
import shutil
import subprocess
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts" / "check-firmware-version.sh"

BASE_CARGO_TOML = """\
[package]
name = "m5remote-rust"
version = "0.18.3"
"""


def _git(root: Path, *args: str) -> None:
    subprocess.run(
        ["git", *args],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    )


def _init_repo(root: Path, version: str = "0.18.3") -> Path:
    root.mkdir(parents=True, exist_ok=True)
    _git(root, "init", "-b", "main")
    _git(root, "config", "user.email", "test@example.com")
    _git(root, "config", "user.name", "test")
    _git(root, "config", "core.quotePath", "true")
    fw_src = root / "firmware" / "src"
    fw_src.mkdir(parents=True, exist_ok=True)
    (root / "firmware" / "Cargo.toml").write_text(
        BASE_CARGO_TOML.replace("0.18.3", version), encoding="utf-8"
    )
    (fw_src / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
    (root / "firmware/sdkconfig.defaults").write_text("CONFIG_ESPTOOLPY_FLASHSIZE_16MB=y\n")
    _git(root, "add", "firmware")
    _git(root, "commit", "-m", "base")
    return root


def _set_version(root: Path, version: str) -> None:
    (root / "firmware" / "Cargo.toml").write_text(
        BASE_CARGO_TOML.replace("0.18.3", version), encoding="utf-8"
    )


def _run(root: Path) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["REPO_ROOT"] = str(root)
    env["FIRMWARE_VERSION_BASE"] = "main"
    return subprocess.run(
        ["bash", str(SCRIPT)],
        capture_output=True,
        text=True,
        env=env,
        cwd=str(REPO_ROOT),
    )


@pytest.mark.parametrize(
    ("path", "affects_build"),
    [
        ("shared/notify-stable/src/lib.rs", True),
        ("shared/notify-stable/Cargo.toml", True),
        ("firmware/build.rs", True),
        ("firmware/config_keys.toml", True),
        ("firmware/sdkconfig.defaults", True),
        ("firmware/partitions.csv", True),
        ("firmware/partition-defaults/build.rs", True),
        ("firmware/Cargo.lock", True),
        ("shared/notify-stable/Cargo.lock", False),
        ("shared/notify-stable/tests/firmware_notice.rs", False),
        ("shared/notify-stable/README.md", False),
        ("firmware/README.md", False),
    ],
)
def test_version_and_package_check_the_same_inputs(tmp_path, path, affects_build):
    root = _init_repo(tmp_path / "repo")
    _git(root, "checkout", "-b", "feature")
    elf = root / "firmware/target/xtensa-esp32-espidf/release/m5remote-rust"
    elf.parent.mkdir(parents=True)
    elf.write_text("0.18.3\n")
    changed = root / path
    changed.parent.mkdir(parents=True, exist_ok=True)
    with changed.open("a") as file:
        file.write("# change\n")
    os.utime(changed, (elf.stat().st_mtime + 10,) * 2)
    _git(root, "add", path)
    _git(root, "commit", "-m", "change without bump")

    scripts = root / "scripts"
    scripts.mkdir()
    for name in ("package-firmware.sh", "firmware-inputs.txt"):
        shutil.copy(REPO_ROOT / "scripts" / name, scripts)
    espflash = root / "espflash"
    espflash.write_text('#!/bin/bash\nprintf "\\351" > "${!#}"\n')
    espflash.chmod(0o755)
    package = subprocess.run(
        ["bash", str(scripts / "package-firmware.sh")],
        env={**os.environ, "PATH": f"{root}:{os.environ['PATH']}"},
        capture_output=True,
        text=True,
    )
    version = _run(root)
    assert (version.returncode != 0) == affects_build, version.stderr
    assert (package.returncode != 0) == affects_build, package.stderr


def test_bumped_passes(tmp_path):
    root = _init_repo(tmp_path / "bumped")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    (root / "firmware" / "Cargo.toml").write_text(
        BASE_CARGO_TOML.replace("0.18.3", "0.19.0"), encoding="utf-8"
    )
    _git(root, "add", ".")
    _git(root, "commit", "-m", "bump")
    proc = _run(root)
    assert proc.returncode == 0, proc.stderr
    assert "FIRMWARE-VERSION OK" in proc.stdout


def test_not_bumped_fails(tmp_path):
    root = _init_repo(tmp_path / "not-bumped")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "change without bump")
    proc = _run(root)
    assert proc.returncode != 0
    assert "FIRMWARE-VERSION FAIL" in proc.stderr


def test_no_firmware_change_passes(tmp_path):
    root = _init_repo(tmp_path / "untouched")
    _git(root, "checkout", "-b", "feature")
    (root / "README.md").write_text("# test\n", encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "docs only")
    proc = _run(root)
    assert proc.returncode == 0, proc.stderr
    assert "FIRMWARE-VERSION OK" in proc.stdout


def test_non_ascii_filename_without_bump_fails(tmp_path):
    root = _init_repo(tmp_path / "non-ascii")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "設定.rs").write_text("// test\n", encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "change without bump")
    proc = _run(root)
    assert proc.returncode != 0
    assert "FIRMWARE-VERSION FAIL" in proc.stderr


def test_prerelease_is_not_higher_than_release(tmp_path):
    root = _init_repo(tmp_path / "prerelease", version="0.19.0")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _set_version(root, "0.19.0-rc.1")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "prerelease")
    proc = _run(root)
    assert proc.returncode != 0
    assert "FIRMWARE-VERSION FAIL" in proc.stderr


def test_build_metadata_is_not_an_increase(tmp_path):
    root = _init_repo(tmp_path / "buildmeta", version="0.19.0")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _set_version(root, "0.19.0+build.1")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "build metadata")
    proc = _run(root)
    assert proc.returncode != 0
    assert "FIRMWARE-VERSION FAIL" in proc.stderr


def test_prerelease_to_release_passes(tmp_path):
    root = _init_repo(tmp_path / "pre-to-rel", version="0.19.0-rc.1")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _set_version(root, "0.19.0")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "release")
    proc = _run(root)
    assert proc.returncode == 0, proc.stderr
    assert "FIRMWARE-VERSION OK" in proc.stdout


def test_huge_prerelease_is_not_greater(tmp_path):
    root = _init_repo(tmp_path / "huge-pre", version="0.19.0-9223372036854775808")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _set_version(root, "0.19.0-1")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "smaller prerelease")
    proc = _run(root)
    assert proc.returncode != 0
    assert "FIRMWARE-VERSION FAIL" in proc.stderr


def test_huge_core_bump_passes(tmp_path):
    root = _init_repo(tmp_path / "huge-core", version="0.19.0")
    _git(root, "checkout", "-b", "feature")
    (root / "firmware" / "src" / "main.rs").write_text("fn main() { }\n", encoding="utf-8")
    _set_version(root, "9223372036854775808.0.0")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "huge bump")
    proc = _run(root)
    assert proc.returncode == 0, proc.stderr
    assert "FIRMWARE-VERSION OK" in proc.stdout
