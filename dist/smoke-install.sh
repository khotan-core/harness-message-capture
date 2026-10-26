#!/usr/bin/env bash
# Offline smoke test for the installer checksum + install path logic.
# Does not hit the network. Run from repo root:
#   ./dist/smoke-install.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="$ROOT/target/release/khotan-observer"
[[ -x "$BIN_SRC" ]] || { echo "build release binary first: cargo build --release" >&2; exit 1; }

fake_release="$(mktemp -d)"
install_root="$(mktemp -d)"
trap 'rm -rf "$fake_release" "$install_root"' EXIT

arch="$(uname -m)"
case "$arch" in
  arm64)  TARGET="aarch64-apple-darwin" ;;
  x86_64) TARGET="x86_64-apple-darwin" ;;
  *) echo "unsupported arch: $arch" >&2; exit 1 ;;
esac

ASSET="khotan-observer-${TARGET}"
cp "$BIN_SRC" "$fake_release/$ASSET"
shasum -a 256 "$fake_release/$ASSET" | awk '{print $1}' > "$fake_release/${ASSET}.sha256"

# Tiny local HTTP server that serves the fake release assets.
python3 - "$fake_release" <<'PY' &
import http.server, os, sys
os.chdir(sys.argv[1])
http.server.ThreadingHTTPServer(("127.0.0.1", 8765), http.server.SimpleHTTPRequestHandler).serve_forever()
PY
SERVER_PID=$!
trap 'kill $SERVER_PID 2>/dev/null || true; rm -rf "$fake_release" "$install_root"' EXIT
sleep 0.3

# Patch the installer URLs via env by wrapping curl? Easier: invoke a
# surgically overridden copy that points BASE at our local server.
patched="$install_root/install.sh"
sed \
  -e "s|https://github.com/\${REPO}/releases/latest/download|http://127.0.0.1:8765|g" \
  -e "s|https://github.com/\${REPO}/releases/download/\${VERSION}|http://127.0.0.1:8765|g" \
  "$ROOT/dist/install.sh" > "$patched"
chmod +x "$patched"

# A throwaway home, so the installer never edits this machine's agent config.
# It holds one dead recorder hook next to one working hook.
fake_home="$install_root/home"
mkdir -p "$fake_home/.claude"
dead='\"/bin/bun\" \"/nowhere/Khotan/Agent Message Capture/releases/v0.1.0/bin/agent-message-capture\" record'
cat > "$fake_home/.claude/settings.json" <<JSON
{
  "theme": "dark",
  "hooks": {
    "Stop": [{"hooks": [{"type": "command", "command": "$dead"}]}],
    "PreToolUse": [{"matcher": "exec", "hooks": [{"type": "command", "command": "./check.sh"}]}]
  }
}
JSON

HOME="$fake_home" \
KHOTAN_OBSERVER_BIN_DIR="$install_root/bin" \
KHOTAN_OBSERVER_SKIP_CONFIGURE=1 \
  bash "$patched"

[[ -x "$install_root/bin/khotan-observer" ]] || { echo "FAIL: binary not installed" >&2; exit 1; }
"$install_root/bin/khotan-observer" 2>&1 | head -1 | grep -q "khotan-observer" \
  || { echo "FAIL: binary did not print help banner" >&2; exit 1; }

settings="$(cat "$fake_home/.claude/settings.json")"
grep -q 'Agent Message Capture' <<<"$settings" \
  && { echo "FAIL: dead recorder hook was not removed" >&2; exit 1; }
grep -q './check.sh' <<<"$settings" && grep -q '"theme": "dark"' <<<"$settings" \
  || { echo "FAIL: repair removed a working hook or setting" >&2; exit 1; }

# A binary that cannot run must stop the install before any config changes.
printf '#!/bin/sh\nexit 1\n' > "$fake_release/$ASSET"
shasum -a 256 "$fake_release/$ASSET" | awk '{print $1}' > "$fake_release/${ASSET}.sha256"
if HOME="$fake_home" KHOTAN_OBSERVER_BIN_DIR="$install_root/broken" \
  KHOTAN_OBSERVER_SKIP_CONFIGURE=1 bash "$patched" >/dev/null 2>&1; then
  echo "FAIL: installer accepted a binary that does not run" >&2; exit 1
fi
[[ ! -e "$install_root/broken/khotan-observer" ]] \
  || { echo "FAIL: broken binary was installed" >&2; exit 1; }

echo "PASS: offline installer smoke test"
