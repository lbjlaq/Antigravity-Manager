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
  *mirror.invalid*|*api.invalid*)
    case "$MOCK_CASE:$*" in
      mirror:*api.invalid*) exit 22 ;;
      valid:*) printf '%s\n' '{"tag_name": "v5.0.7"}' ;;
      *) printf '%s\n' '{"message": "no tag metadata"}' ;;
    esac ;;
  */releases/latest*)
    printf '%s' 'https://github.com/lbjlaq/Antigravity-Manager/releases/tag/v5.0.8' ;;
  *) exit 91 ;;
esac
"""
        )
        curl.chmod(0o755)
        target = root / "installation"
        for case, expected in (("direct", "5.0.8"), ("mirror", "5.0.8"), ("valid", "5.0.7")):
            env = dict(
                os.environ,
                PATH=f"{root}:{os.environ['PATH']}",
                REPO="lbjlaq/Antigravity-Manager",
                MOCK_CASE=case,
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
            assert not target.exists(), "dry run must not install files"
            print(f"{case}: selected v{expected}; dry run left installation untouched")


if __name__ == "__main__":
    main()
