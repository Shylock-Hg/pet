#!/usr/bin/env python3
"""Run after cargo build -p petd on Linux. Uses an isolated ALSA file sink."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import urllib.request


def check(work):
    pcm = work / "chime.raw"
    config = work / "asound.conf"
    config.write_text(
        'pcm.!default { type file slave.pcm { type null } '
        f'file "{pcm}" format "raw" }}\n'
    )
    env = dict(
        os.environ, ALSA_CONFIG_PATH=str(config), PET_SOUND="1", PET_SOUND_VOLUME="1"
    )
    env.pop("PET_API_TOKEN", None)
    daemon = subprocess.Popen(
        ["target/debug/petd", "--listen", "127.0.0.1:0", "--no-state"],
        stdout=subprocess.PIPE,
        pipesize=4096,
        env=env,
    )
    try:
        daemon.stdout.readline()
        api = daemon.stdout.readline().decode().split()[-1] + "/v1/alerts"

        # Leave stdout unread until after the repeat interval.
        def request(method, **alert):
            req = urllib.request.Request(
                api,
                method=method,
                data=json.dumps(alert).encode() if alert else None,
                headers={"Content-Type": "application/json"},
            )
            with urllib.request.urlopen(req, timeout=2) as response:
                return json.load(response)

        request("POST", title="First")
        for _ in range(100):
            if pcm.exists() and pcm.stat().st_size:
                break
            time.sleep(0.01)
        else:
            raise AssertionError("no initial chime")

        # Each long line exceeds 1 KiB, so the fourth cannot fit in the pipe.
        for _ in range(4):
            request("POST", title="Long" * 20, body="x" * 1000)
        request("POST", title="Last")
        assert request("DELETE")["dismissed"] == 6
        assert request("GET")["alerts"] == []
        time.sleep(0.15)
        last_write = pcm.stat().st_mtime_ns
        time.sleep(1.45)
        assert pcm.stat().st_mtime_ns == last_write, "chime repeated with stdout blocked"

        # Fill the log backlog as well, keeping the same pipe unread.
        for index in range(40):
            request("POST", title=f"Burst-{index}")
        request("DELETE")
        time.sleep(0.15)
    finally:
        daemon.terminate()
        output, _ = daemon.communicate(timeout=3)
    assert daemon.returncode == 0
    assert b"[info] Last:" in output
    lines = [line for line in output.splitlines() if line.startswith(b"[info] Burst-")]
    assert 0 < len(lines) <= 32
    for index, line in enumerate(lines):
        assert line.startswith(f"[info] Burst-{index}:".encode()), "expected FIFO logs"


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        check(Path(directory))
