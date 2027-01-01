"""Run with python3 scripts/test-install-headless-fallback.py (no network)."""

import os
from pathlib import Path
import subprocess
import tempfile


INSTALLER = Path(__file__).with_name("install-headless.sh")


def main():
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        curl = root / "curl"
        curl.write_text(
            r"""#!/bin/sh
case "$*" in
  *mirror.invalid*)
    printf 'mirror-no-tag\n' >> "$MOCK_LOG"
    printf '%s\n' '{"message": "no tag metadata"}' ;;
  *api.invalid*)
    case "$MOCK_CASE" in
      mirror) printf 'api-fail\n' >> "$MOCK_LOG"; exit 22 ;;
      malformed) printf 'api-malformed\n' >> "$MOCK_LOG"; printf '%s\n' '{"tag_name": "v5.0.7 invalid"}' ;;
      valid) printf 'api-tag\n' >> "$MOCK_LOG"; printf '%s\n' '{"tag_name": "v5.0.7"}' ;;
      *) printf 'api-no-tag\n' >> "$MOCK_LOG"; printf '%s\n' '{"message": "no tag metadata"}' ;;
    esac ;;
  */releases/latest*)
    printf 'redirect\n' >> "$MOCK_LOG"
    printf '%s' 'https://github.com/lbjlaq/Antigravity-Manager/releases/tag/v5.0.8' ;;
  *) exit 91 ;;
esac
"""
        )
        curl.chmod(0o755)
        target = root / "installation"
        log = root / "calls.log"
        for case, expected, calls, warn in (
            ("direct", "5.0.8", ["api-no-tag", "redirect"], "API 返回版本格式异常"),
            ("mirror", "5.0.8", ["api-fail", "mirror-no-tag", "redirect"], "镜像 API 未返回有效版本"),
            ("malformed", "5.0.8", ["api-malformed", "redirect"], "API 返回版本格式异常"),
            ("valid", "5.0.7", ["api-tag"], ""),
        ):
            log.write_text("")
            env = dict(
                os.environ,
                PATH=f"{root}:{os.environ['PATH']}",
                REPO="lbjlaq/Antigravity-Manager",
                MOCK_CASE=case,
                MOCK_LOG=str(log),
                DRY_RUN="1",
                GITHUB_API="https://api.invalid/releases",
                INSTALL_DIR=str(target),
                TARGET_OS="Linux",
                TARGET_ARCH="arm64",
                VERSION="",
                ASSET_DIR="",
                GITHUB_MIRROR="https://mirror.invalid" if case == "mirror" else "",
            )
            result = subprocess.run(
                ["bash", str(INSTALLER)], env=env, text=True, capture_output=True, timeout=10
            )
            assert result.returncode == 0, (case, result.stdout, result.stderr)
            assert f"v{expected}/antigravity-server-linux-aarch64.tar.gz" in result.stdout, case
            assert log.read_text().splitlines() == calls, (case, log.read_text())
            if warn:
                assert warn in result.stderr, (case, result.stderr)
            assert not target.exists(), "dry run must not install files"
            print(f"{case}: selected v{expected}; dry run left installation untouched")

        for version, valid in (("v5.0.9-beta.4", True), ("5.0.9/unexpected", False)):
            log.write_text("")
            result = subprocess.run(
                ["bash", str(INSTALLER)], env=dict(env, VERSION=version),
                text=True, capture_output=True, timeout=10,
            )
            assert (result.returncode == 0) == valid, (version, result.stdout, result.stderr)
            if valid:
                assert f"v{version.lstrip('v')}/antigravity-server-linux-aarch64.tar.gz" in result.stdout
            else:
                assert "VERSION 格式错误" in result.stderr
            assert not log.read_text(), "explicit version must not perform metadata discovery"
            assert not target.exists(), "dry run must not install files"


if __name__ == "__main__":
    main()
