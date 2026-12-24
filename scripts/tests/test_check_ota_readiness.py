import hashlib
import hmac
import json
import os
import shutil
import subprocess
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

import pytest


@pytest.mark.parametrize(
    ("binary", "placed_version", "served_version", "has_dist", "ready"),
    [
        (b"\xe9new", "2", "2", True, True),
        (b"\xe9old", "2", "2", True, False),
        (b"\xe9new", "1", "1", True, False),
        (b"\xe9new", "1", "2", True, False),
        (b"\xe9new", "2", "1", True, False),
        (b"\xe9old", "1", "1", False, True),
    ],
)
def test_ota_matches_package(tmp_path, binary, placed_version, served_version, has_dist, ready):
    scripts = tmp_path / "scripts"
    firmware = tmp_path / "firmware"
    bridge = tmp_path / "m5stack-pc-bridge"
    for directory in (scripts, firmware, bridge):
        directory.mkdir()
    script = scripts / "check-ota-readiness.sh"
    shutil.copy(Path(__file__).resolve().parents[1] / script.name, script)
    secret = "test-only"
    (firmware / "config.toml").write_text(f'bridge_shared_secret = "{secret}"\n')
    (bridge / "config.toml").write_text(f'shared_secret = "{secret}"\n')
    (firmware / "partitions.csv").write_text("ota_0,app,ota_0,,1M\n")
    (bridge / "firmware.bin").write_bytes(binary)
    (bridge / "firmware.version").write_text(placed_version + "\n")
    if has_dist:
        dist = firmware / "dist"
        dist.mkdir()
        (dist / "firmware.bin").write_bytes(b"\xe9new")
        (dist / "firmware.version").write_text("2\n")

    digest = hashlib.sha256(binary).hexdigest()
    canonical = f"FIRMWARE-MANIFEST-v1\n{served_version}\n{len(binary)}\n{digest}\n1"
    manifest = {
        "version": served_version,
        "size": len(binary),
        "sha256": digest,
        "created_at": "1",
        "signature": hmac.new(secret.encode(), canonical.encode(), "sha256").hexdigest(),
    }

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(manifest).encode())

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        server.timeout = 10
        thread = Thread(target=server.handle_request)
        thread.start()
        result = subprocess.run(
            ["bash", str(script)],
            env={
                **os.environ,
                "OTA_BRIDGE_DIR": str(bridge),
                "OTA_BRIDGE_URL": f"http://127.0.0.1:{server.server_port}",
                "no_proxy": "127.0.0.1",
            },
            capture_output=True,
            text=True,
        )
        thread.join()
    assert result.returncode == (0 if ready else 1), result.stdout
