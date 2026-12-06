#!/usr/bin/env bash
# setup-probe.sh — install the Bangumi Status probe on THIS machine as a
# hardened systemd service. For probe operators; see CONTRIBUTING-PROBE.md.
#
# Run as root on the host that will be the probe.
#
# Required env (the console at https://bgm-status.ry.mk/console prints them):
#   PROBE_ID         e.g. alice-tokyo
#   REGION           ISO 3166-1 alpha-2 country code, e.g. jp / us / de
#   PROBE_TOKEN      the token issued for this probe (INGEST_SECRET also works
#                    for legacy shared tokens)
#
# Optional env:
#   AGG_URL          aggregator base URL (default https://bgm-status.ry.mk)
#   BGM_COOKIE       Cookie header of a signed-in bangumi.tv session
#   BGM_API_TOKEN    personal access token (https://next.bgm.tv/demo/access-token);
#                    not needed if you let the console hand your OAuth token to
#                    your probes
#   BGM_USER_AGENT   the User-Agent of the browser the cookie came from
#   AUTO_UPDATE      false to never install signed updates (default: on)
#   INTERVAL         override the aggregator's check interval, e.g. 60s
#   PROBE_BIN        a probe binary to install instead of downloading the
#                    latest release
set -euo pipefail

: "${PROBE_ID:?PROBE_ID is required}"
: "${REGION:?REGION is required}"
TOKEN="${PROBE_TOKEN:-${INGEST_SECRET:-}}"
[[ -n "$TOKEN" ]] || { echo "PROBE_TOKEN is required"; exit 1; }
AGG_URL="${AGG_URL:-https://bgm-status.ry.mk}"
REPO="https://github.com/maho0x/bangumi-status/releases/latest/download"

if [[ $EUID -ne 0 ]]; then
  echo "must run as root (writes /opt/bangumi-status, /etc/bangumi-status and /etc/systemd/system)"
  exit 1
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

if [[ -z "${PROBE_BIN:-}" ]]; then
  case "$(uname -m)" in
    x86_64 | amd64) ARCH=amd64 TRIPLE=x86_64-unknown-linux-musl ;;
    aarch64 | arm64) ARCH=arm64 TRIPLE=aarch64-unknown-linux-musl ;;
    *) echo "unsupported architecture $(uname -m); build from source or use Docker"; exit 1 ;;
  esac
  echo ">> downloading probe-linux-$ARCH"
  curl -fsSL "$REPO/probe-linux-$ARCH" -o "$TMP/probe"
  curl -fsSL "$REPO/probe-release.json" -o "$TMP/release.json"
  # The release manifest lists every binary's SHA-256.
  WANT="$(python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); print(next(a["sha256"] for a in m["assets"] if a["target"]==sys.argv[2]))' "$TMP/release.json" "$TRIPLE" 2>/dev/null || true)"
  if [[ -n "$WANT" ]]; then
    echo "$WANT  $TMP/probe" | sha256sum -c --quiet || { echo "checksum mismatch"; exit 1; }
  else
    echo "note: could not read the release manifest (python3 missing?); checksum not verified" >&2
  fi
  PROBE_BIN="$TMP/probe"
fi
[[ -f "$PROBE_BIN" ]] || { echo "probe binary not found at $PROBE_BIN"; exit 1; }
"$PROBE_BIN" --version

install -d -m 0755 /opt/bangumi-status
install -d -m 0750 /etc/bangumi-status
install -m 0755 "$PROBE_BIN" /opt/bangumi-status/probe

ENV_FILE=/etc/bangumi-status/probe.env
umask 077
{
  printf 'PROBE_ID=%s\n' "$PROBE_ID"
  printf 'REGION=%s\n' "$REGION"
  printf 'AGG_URL=%s\n' "$AGG_URL"
  printf 'PROBE_TOKEN=%s\n' "$TOKEN"
  [[ -n "${BGM_USER_AGENT:-}" ]] && printf 'BGM_USER_AGENT=%s\n' "$BGM_USER_AGENT"
  [[ -n "${BGM_COOKIE:-}" ]] && printf 'BGM_COOKIE=%s\n' "$BGM_COOKIE"
  [[ -n "${BGM_API_TOKEN:-}" ]] && printf 'BGM_API_TOKEN=%s\n' "$BGM_API_TOKEN"
  [[ -n "${AUTO_UPDATE:-}" ]] && printf 'AUTO_UPDATE=%s\n' "$AUTO_UPDATE"
  true
} > "$ENV_FILE"
chmod 600 "$ENV_FILE"

ARGS=""
[[ -n "${INTERVAL:-}" ]] && ARGS=" --interval ${INTERVAL}"

mkdir -p /etc/systemd/system
cat > /etc/systemd/system/bangumi-probe.service <<EOF
[Unit]
Description=Bangumi Status Probe
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
EnvironmentFile=/etc/bangumi-status/probe.env
ExecStart=/opt/bangumi-status/probe${ARGS}
# Signed self-updates are staged here; /opt stays read-only.
StateDirectory=bangumi-probe
Restart=on-failure
RestartSec=10s
StandardOutput=journal
StandardError=journal

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
ProtectProc=invisible
RestrictAddressFamilies=AF_INET AF_INET6
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
CapabilityBoundingSet=
AmbientCapabilities=
UMask=0077

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable bangumi-probe.service
systemctl restart bangumi-probe.service
sleep 3
systemctl --no-pager status bangumi-probe.service | head -15

echo
echo ">> probe installed. Logs: journalctl -u bangumi-probe -f"
echo ">> it shows up in the console within a minute; it starts on probation."
