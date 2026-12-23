import csv
import importlib.util
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"


def _load_script(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS_DIR / filename)
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


config_keys = _load_script("config_keys", "config_keys.py")
provision = _load_script("provision_firmware_nvs", "provision-firmware-nvs.py")

BASE_CONFIG = """\
wifi_ssid = "test-ssid"
wifi_password = "test-password"
pc_mac_address = "AA:BB:CC:DD:EE:FF"
wol_port = 9
bridge_port = 18080
bridge_shared_secret = "test-secret"
pc_ip_address = "192.168.1.100"
telegram_bot_token = "test-token"
telegram_allowed_user_id = "12345"
telegram_long_poll_timeout_seconds = 20
telegram_confirm_ttl_secs = 60
"""


def _base_config(tmp_path: Path, extra: str = "") -> Path:
    path = tmp_path / "config.toml"
    path.write_text(BASE_CONFIG + extra, encoding="utf-8")
    return path


def _config_overriding(tmp_path: Path, fragment: str) -> Path:
    key = fragment.split("=", 1)[0].strip()
    lines = [line for line in BASE_CONFIG.splitlines() if not line.startswith(f"{key} =")]
    path = tmp_path / "config.toml"
    path.write_text("\n".join(lines) + "\n" + fragment + "\n", encoding="utf-8")
    return path


def test_derive_mappings_exposes_shared_definitions():
    keys = config_keys.derive_mappings()
    assert len(keys) == 16
    by_key = {key.toml_key: key for key in keys}

    wol_port = by_key["wol_port"]
    assert wol_port.nvs_keys == ("wol_port",)
    assert wol_port.int_ty == "U16"
    assert wol_port.int_range == (1, 0xFFFF)
    assert not wol_port.optional

    bridge_port = by_key["bridge_port"]
    assert bridge_port.toml_alias == "agent_port"
    assert bridge_port.nvs_keys == ("bridge_port", "agent_port")
    assert bridge_port.int_range == (1, 0xFFFF)

    status_port = by_key["pc_status_port"]
    assert status_port.nvs_keys == ("status_port",)
    assert status_port.int_ty == "U16"
    assert status_port.int_range is None
    assert status_port.optional

    brightness = by_key["brightness"]
    assert brightness.int_ty == "U8"
    assert brightness.int_range == (0, 100)
    assert brightness.optional

    assert by_key["daily_report_hour"].int_range == (-1, 23)
    assert by_key["timezone_offset_hours"].int_range == (-12, 14)

    alexa = by_key["alexa_worker_url"]
    assert alexa.nvs_keys == ("alexa_url",)
    assert alexa.int_ty is None
    assert alexa.optional


def test_config_key_table_matches_readme():
    assert config_keys.check() == []


def test_check_reports_missing_readme_row(tmp_path):
    firmware_dir = tmp_path / "firmware"
    firmware_dir.mkdir()
    (firmware_dir / "config_keys.toml").write_text(
        (REPO_ROOT / "firmware" / "config_keys.toml").read_text(encoding="utf-8"),
        encoding="utf-8",
    )
    (firmware_dir / "README.md").write_text(
        "対応するNVS key:\n\n| NVS key | config.toml key |\n|---|---|\n\n",
        encoding="utf-8",
    )
    problems = config_keys.check(firmware_dir)
    assert any("README表に無い" in problem for problem in problems)


def test_load_config_applies_legacy_toml_keys(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(
        BASE_CONFIG.replace("bridge_port = 18080\n", "")
        .replace('bridge_shared_secret = "test-secret"\n', "")
        + 'agent_port = 18081\nagent_shared_secret = "legacy-secret"\n',
        encoding="utf-8",
    )
    keys = config_keys.derive_mappings()
    data = provision.load_config(path, keys)
    assert data["bridge_port"] == 18081
    assert data["bridge_shared_secret"] == "legacy-secret"


def test_load_config_prefers_current_toml_key_over_legacy(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(
        BASE_CONFIG + 'agent_port = 1\nagent_shared_secret = "legacy-secret"\n',
        encoding="utf-8",
    )
    data = provision.load_config(path, config_keys.derive_mappings())
    assert data["bridge_port"] == 18080
    assert data["bridge_shared_secret"] == "test-secret"


@pytest.mark.parametrize(
    ("current", "expected_key"),
    [
        ("", "agent_shared_secret"),
        ("bridge_shared_secret = 'dummy-value'", "bridge_shared_secret"),
        ("bridge_shared_secret = ''", None),
        ("bridge_shared_secret = 123", None),
    ],
)
def test_ota_secret_key_precedence(tmp_path, current, expected_key):
    for directory in ("scripts", "firmware", "m5stack-pc-bridge"):
        (tmp_path / directory).mkdir()
    script = tmp_path / "scripts/check-ota-readiness.sh"
    shutil.copy(SCRIPTS_DIR / script.name, script)
    (tmp_path / "firmware/config.toml").write_text(
        f"{current}\nagent_shared_secret = 'dummy-value'\n"
    )
    (tmp_path / "m5stack-pc-bridge/config.toml").write_text("shared_secret = 'dummy-value'\n")
    result = subprocess.run(
        ["bash", str(script)],
        env={**os.environ, "OTA_BRIDGE_URL": "offline://test", "OTA_BRIDGE_DIR": str(tmp_path)},
        capture_output=True,
        text=True,
    )
    assert "dummy-value" not in result.stdout + result.stderr
    secret_check = result.stdout.splitlines()[0]
    if expected_key is None:
        assert secret_check.startswith("[FAIL]")
    else:
        assert secret_check.startswith("[OK]")
        assert expected_key in secret_check


def test_write_csv_skips_missing_optional_keys_and_writes_legacy_nvs_keys(tmp_path):
    keys = config_keys.derive_mappings()
    config = provision.load_config(_base_config(tmp_path), keys)
    csv_path = tmp_path / "nvs.csv"
    provision.write_csv(csv_path, config, keys)

    with csv_path.open(encoding="utf-8", newline="") as fp:
        rows = list(csv.DictReader(fp))

    by_nvs_key = {row["key"]: row["value"] for row in rows if row["type"] == "data"}
    assert by_nvs_key["wifi_ssid"] == "test-ssid"
    assert by_nvs_key["wifi_pass"] == "test-password"
    assert by_nvs_key["pc_mac"] == "AA:BB:CC:DD:EE:FF"
    assert by_nvs_key["bridge_port"] == "18080"
    assert by_nvs_key["agent_port"] == "18080"
    assert by_nvs_key["bridge_secret"] == "test-secret"
    assert by_nvs_key["agent_secret"] == "test-secret"
    for optional_nvs_key in (
        "status_port",
        "report_hour",
        "tz_offset",
        "brightness",
        "alexa_url",
    ):
        assert optional_nvs_key not in by_nvs_key


def test_write_csv_contains_optional_values(tmp_path):
    keys = config_keys.derive_mappings()
    extra = """\
pc_status_port = 8080
daily_report_hour = 7
timezone_offset_hours = 9
brightness = 80
alexa_worker_url = "wss://example.invalid/ws"
"""
    config = provision.load_config(_base_config(tmp_path, extra), keys)
    csv_path = tmp_path / "nvs.csv"
    provision.write_csv(csv_path, config, keys)

    with csv_path.open(encoding="utf-8", newline="") as fp:
        rows = list(csv.DictReader(fp))

    assert rows[0] == {"key": "m5remote", "type": "namespace", "encoding": "", "value": ""}
    by_nvs_key = {row["key"]: row["value"] for row in rows if row["type"] == "data"}
    assert by_nvs_key["status_port"] == "8080"
    assert by_nvs_key["report_hour"] == "7"
    assert by_nvs_key["tz_offset"] == "9"
    assert by_nvs_key["brightness"] == "80"
    assert by_nvs_key["alexa_url"] == "wss://example.invalid/ws"


@pytest.mark.parametrize(
    ("toml_fragment", "message_key"),
    [
        ("brightness = 101", "brightness"),
        ("brightness = -1", "brightness"),
        ('brightness = "80"', "brightness"),
        ("brightness = 80.5", "brightness"),
        ("daily_report_hour = 24", "daily_report_hour"),
        ("daily_report_hour = -2", "daily_report_hour"),
        ("timezone_offset_hours = -13", "timezone_offset_hours"),
        ("timezone_offset_hours = 15", "timezone_offset_hours"),
        ("wol_port = 0", "wol_port"),
        ("wol_port = 65536", "wol_port"),
        ("pc_status_port = 65536", "pc_status_port"),
        ("telegram_long_poll_timeout_seconds = 0", "telegram_long_poll_timeout_seconds"),
    ],
)
def test_load_config_rejects_invalid_integer_values(tmp_path, toml_fragment, message_key):
    path = _config_overriding(tmp_path, toml_fragment)
    with pytest.raises(ValueError, match=message_key):
        provision.load_config(path, config_keys.derive_mappings())


@pytest.mark.parametrize(
    "toml_fragment",
    [
        "brightness = 0",
        "brightness = 100",
        "daily_report_hour = -1",
        "daily_report_hour = 23",
        "timezone_offset_hours = -12",
        "timezone_offset_hours = 14",
        "wol_port = 1",
        "wol_port = 65535",
        "pc_status_port = 0",
        "pc_status_port = 65535",
    ],
)
def test_load_config_accepts_boundary_values(tmp_path, toml_fragment):
    path = _config_overriding(tmp_path, toml_fragment)
    data = provision.load_config(path, config_keys.derive_mappings())
    assert data


def test_load_config_rejects_missing_required_key(tmp_path):
    path = tmp_path / "config.toml"
    path.write_text(
        BASE_CONFIG.replace('pc_ip_address = "192.168.1.100"\n', ""),
        encoding="utf-8",
    )
    with pytest.raises(ValueError, match="pc_ip_address"):
        provision.load_config(path, config_keys.derive_mappings())
