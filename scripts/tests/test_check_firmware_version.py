import subprocess
from pathlib import Path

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


def _init_repo(root: Path) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    _git(root, "init", "-b", "main")
    _git(root, "config", "user.email", "test@example.com")
    _git(root, "config", "user.name", "test")
    fw_src = root / "firmware" / "src"
    fw_src.mkdir(parents=True, exist_ok=True)
    (root / "firmware" / "Cargo.toml").write_text(BASE_CARGO_TOML, encoding="utf-8")
    (fw_src / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-m", "base")
    return root


def _run(root: Path) -> subprocess.CompletedProcess[str]:
    import os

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
