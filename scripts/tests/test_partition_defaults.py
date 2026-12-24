import os
import shutil
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]


@pytest.mark.parametrize("generator", ["bash", "rust"])
def test_partition_defaults_only_written_when_changed(tmp_path, generator):
    firmware = tmp_path / "firmware"
    manifest = firmware / "partition-defaults"
    manifest.mkdir(parents=True)
    csv = firmware / "partitions.csv"
    csv.write_text("# slots\nota_0,app,ota_0,,2M,\n")
    defaults = firmware / "sdkconfig.partition-table.defaults"
    env = dict(os.environ, CARGO_MANIFEST_DIR=str(manifest))

    binary = tmp_path / "build"
    subprocess.run(
        ["rustc", "--edition=2024", ROOT / "firmware/partition-defaults/build.rs", "-o", binary],
        check=True,
    )
    scripts = tmp_path / "scripts"
    scripts.mkdir()
    shutil.copy(ROOT / "scripts/build-firmware.sh", scripts)
    for name in (
        "check-local-firmware-secrets.sh",
        "check-firmware-build-log-secrets.py",
        "verify-partition-table.py",
    ):
        (scripts / name).touch()
    (firmware / "config.toml").touch()
    for name in ("cargo", "rustup", "ldproxy"):
        tool = tmp_path / name
        tool.write_text("#!/bin/sh\necho esp\n")
        tool.chmod(0o755)
    env.update(HOME=str(tmp_path), PATH=f"{tmp_path}:{env['PATH']}")

    bash = ["bash", scripts / "build-firmware.sh"]
    first, command = (bash, [binary]) if generator == "rust" else ([binary], bash)
    subprocess.run(first, env=env, check=True)
    original = defaults.read_bytes()
    assert bytes(csv) in original

    os.utime(defaults, (1, 1))
    subprocess.run(command, env=env, check=True)
    assert defaults.stat().st_mtime == 1

    defaults.write_bytes(original + b"\n")
    subprocess.run(command, env=env, check=True)
    assert defaults.read_bytes() == original

    csv.write_text("# slots\nota_0,app,ota_0,,3M,\n")
    subprocess.run(command, env=env, check=True)
    assert defaults.read_bytes() != original
