#!/usr/bin/env bash
# setup-probe.sh — install the Bangumi Status probe on THIS machine as a
# hardened systemd service. For probe operators; see CONTRIBUTING-PROBE.md.
#
# Run as root on the host that will be the probe. The console prints the
# command; all it needs is the probe's token:
#
#   curl -fsSL https://bgm-status.ry.mk/install-probe.sh | sudo PROBE_TOKEN=bgsp_... bash
#
# Required env:
#   PROBE_TOKEN      the token the console issued for this probe. It names the
#                    probe and its region, so nothing else is required.
#                    (Legacy shared tokens go in INGEST_SECRET or PROBE_TOKEN
#                    and also need PROBE_ID and REGION.)
#
# Optional env:
#   BGM_COOKIE       Cookie header of a signed-in bangumi.tv session
#   BGM_USER_AGENT   the User-Agent of the browser the cookie came from
#   BGM_API_TOKEN    personal access token (https://next.bgm.tv/demo/access-token);
#                    not needed when the console hands your OAuth token to
#                    your probes (the default for new operators)
#   PROBE_ID, REGION override what the token says (REGION: ISO 3166-1 alpha-2)
#   AGG_URL          aggregator base URL (default below)
#   AUTO_UPDATE      false to never install signed updates (default: on)
#   INTERVAL         override the aggregator's check interval, e.g. 60s
#   PROBE_BIN        a probe binary to install instead of downloading the
#                    latest release
#
# Upgrading: run it again on a host that already has a probe (including the
# old Go probe). Every setting not given in the environment is kept from the
# existing probe.env, and so are the service's flags; set a variable to an
# empty value (e.g. BGM_API_TOKEN=) to drop it. The previous binary, env and
# unit are kept as *.prev.
set -euo pipefail

# The aggregator serving this script rewrites this line to itself.
DEFAULT_AGG_URL=https://bgm-status.ry.mk

if [[ $EUID -ne 0 ]]; then
  echo "must run as root (writes /opt/bangumi-status, /etc/bangumi-status and /etc/systemd/system)"
  exit 1
fi

ENV_FILE=/etc/bangumi-status/probe.env
UNIT=/etc/systemd/system/bangumi-probe.service
KEPT=(PROBE_ID REGION AGG_URL PROBE_TOKEN INGEST_SECRET BGM_USER_AGENT BGM_COOKIE BGM_COOKIE_JSON BGM_API_TOKEN AUTO_UPDATE)

UPGRADE=""
FROM_FILE=" "
if [[ -f "$ENV_FILE" ]]; then
  UPGRADE=1
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ "$line" =~ ^[[:space:]]*([A-Z_][A-Z0-9_]*)=(.*)$ ]] || continue
    key="${BASH_REMATCH[1]}" val="${BASH_REMATCH[2]}"
    [[ " ${KEPT[*]} " == *" $key "* ]] || continue
    # What the caller passed wins, even when empty.
    [[ -v "$key" ]] && continue
    # systemd strips one pair of surrounding quotes.
    if [[ "$val" =~ ^\"(.*)\"$ || "$val" =~ ^\'(.*)\'$ ]]; then val="${BASH_REMATCH[1]}"; fi
    printf -v "$key" '%s' "$val"
    FROM_FILE+="$key "
  done < "$ENV_FILE"
fi

TOKEN="${PROBE_TOKEN:-${INGEST_SECRET:-}}"
[[ -n "$TOKEN" ]] || { echo "PROBE_TOKEN is required: issue one at $DEFAULT_AGG_URL/console"; exit 1; }
# Only console-issued tokens (bgsp_...) name their probe.
if [[ "$TOKEN" != bgsp_* ]]; then
  : "${PROBE_ID:?PROBE_ID is required with a legacy token}"
  : "${REGION:?REGION is required with a legacy token}"
fi
# Commands from the bot carry <Cookie> / <浏览器 UA> placeholders; docs use "...".
for key in BGM_COOKIE BGM_USER_AGENT; do
  val="${!key:-}"
  if [[ "$val" == *"<"*">"* || "$val" == *"..."* || "$val" == *"…"* ]]; then
    echo "$key still holds a placeholder ($val): put your own value there, or leave it out to check public pages only"
    exit 1
  fi
done
AGG_URL="${AGG_URL:-$DEFAULT_AGG_URL}"
# A base URL; old installs carry the v1 ingest endpoint, as the probe accepts.
AGG_URL="${AGG_URL%/}"
AGG_URL="${AGG_URL%/api/ingest}"
REPO="https://github.com/maho0x/bangumi-status/releases/latest/download"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Check the token before touching anything.
PLAN_URL="$AGG_URL/api/v2/probe/plan"
[[ -n "${PROBE_ID:-}" ]] && PLAN_URL="$PLAN_URL?probe=$PROBE_ID"
# The header goes through a file so the token stays out of the process list.
printf 'Authorization: Bearer %s\n' "$TOKEN" > "$TMP/auth"
CODE="$(curl -sS -o "$TMP/plan.json" -w '%{http_code}' -H @"$TMP/auth" "$PLAN_URL" 2>/dev/null || true)"
case "$CODE" in
  200)
    NAMED="$(sed -n 's/.*"probe":"\([^"]*\)".*/\1/p' "$TMP/plan.json")"
    NAMED_REGION="$(sed -n 's/.*"region":"\([^"]*\)".*/\1/p' "$TMP/plan.json")"
    if [[ -n "$NAMED" && -n "${PROBE_ID:-}" && "$PROBE_ID" != "$NAMED" ]]; then
      if [[ "$FROM_FILE" != *" PROBE_ID "* ]]; then
        echo "PROBE_ID is $PROBE_ID but this token was issued for $NAMED; drop PROBE_ID or use that probe's token"
        exit 1
      fi
      # A new token for another probe replaces the old identity.
      echo ">> this token is for $NAMED; dropping PROBE_ID=$PROBE_ID from the old settings"
      PROBE_ID=""
      [[ "$FROM_FILE" == *" REGION "* ]] && REGION=""
    fi
    echo ">> token accepted: probe ${PROBE_ID:-${NAMED:-?}}, region ${REGION:-${NAMED_REGION:-?}}"
    ;;
  401 | 403)
    echo "the aggregator rejected this token ($AGG_URL, HTTP $CODE)."
    echo "check that it was copied whole, or issue a new one at $AGG_URL/console"
    exit 1
    ;;
  *)
    echo "note: could not check the token against $AGG_URL (HTTP ${CODE:-none}); installing anyway" >&2
    ;;
esac

# Flags of the existing service (e.g. -main-auth-only) survive an upgrade.
ARGS=""
if [[ -n "${INTERVAL:-}" ]]; then
  ARGS=" --interval ${INTERVAL}"
elif [[ -n "$UPGRADE" && -f "$UNIT" ]]; then
  ARGS="$(sed -n 's|^ExecStart=/opt/bangumi-status/probe\( .*\)$|\1|p' "$UNIT" | head -n 1)"
fi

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
  chmod 0755 "$TMP/probe"
  PROBE_BIN="$TMP/probe"
fi
[[ -f "$PROBE_BIN" ]] || { echo "probe binary not found at $PROBE_BIN"; exit 1; }
"$PROBE_BIN" --version

install -d -m 0755 /opt/bangumi-status
install -d -m 0750 /etc/bangumi-status
if [[ -n "$UPGRADE" ]]; then
  [[ -f /opt/bangumi-status/probe ]] && cp -p /opt/bangumi-status/probe /opt/bangumi-status/probe.prev
  cp -p "$ENV_FILE" "$ENV_FILE.prev"
  [[ -f "$UNIT" ]] && cp -p "$UNIT" /etc/bangumi-status/bangumi-probe.service.prev
fi
install -m 0755 "$PROBE_BIN" /opt/bangumi-status/probe

umask 077
{
  # PROBE_ID and REGION only when given: a console token names both.
  [[ -n "${PROBE_ID:-}" ]] && printf 'PROBE_ID=%s\n' "$PROBE_ID"
  [[ -n "${REGION:-}" ]] && printf 'REGION=%s\n' "$REGION"
  printf 'AGG_URL=%s\n' "$AGG_URL"
  printf 'PROBE_TOKEN=%s\n' "$TOKEN"
  [[ -n "${BGM_USER_AGENT:-}" ]] && printf 'BGM_USER_AGENT=%s\n' "$BGM_USER_AGENT"
  [[ -n "${BGM_COOKIE:-}" ]] && printf 'BGM_COOKIE=%s\n' "$BGM_COOKIE"
  [[ -n "${BGM_COOKIE_JSON:-}" ]] && printf 'BGM_COOKIE_JSON=%s\n' "$BGM_COOKIE_JSON"
  [[ -n "${BGM_API_TOKEN:-}" ]] && printf 'BGM_API_TOKEN=%s\n' "$BGM_API_TOKEN"
  [[ -n "${AUTO_UPDATE:-}" ]] && printf 'AUTO_UPDATE=%s\n' "$AUTO_UPDATE"
  true
} > "$ENV_FILE"
chmod 600 "$ENV_FILE"

mkdir -p /etc/systemd/system
cat > "$UNIT" <<EOF
[Unit]
Description=Bangumi Status Probe
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
DynamicUser=yes
EnvironmentFile=/etc/bangumi-status/probe.env
ExecStart=/opt/bangumi-status/probe${ARGS}
# Signed self-updates are staged here; /opt stays read-only. systemd mounts
# a DynamicUser= state directory noexec, so it has to be allowed to run them.
StateDirectory=bangumi-probe
ExecPaths=/var/lib/bangumi-probe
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
if [[ -n "$UPGRADE" ]]; then
  echo ">> probe upgraded with its existing settings. Logs: journalctl -u bangumi-probe -f"
  echo ">> undo: mv /opt/bangumi-status/probe.prev /opt/bangumi-status/probe; mv $ENV_FILE.prev $ENV_FILE;"
  echo ">>       mv /etc/bangumi-status/bangumi-probe.service.prev $UNIT; systemctl daemon-reload; systemctl restart bangumi-probe"
else
  echo ">> probe installed. Logs: journalctl -u bangumi-probe -f"
  echo ">> it goes live in $AGG_URL/console within a minute and starts on probation."
fi
if [[ -z "${BGM_COOKIE:-}${BGM_COOKIE_JSON:-}" ]]; then
  echo
  echo "!! no BGM_COOKIE: this probe checks public pages only. The signed-in pages of"
  echo "!! bgm.tv and bangumi.tv, the checks that raise alerts, need your cookie. Run this"
  echo "!! again with BGM_COOKIE='<cookie>' BGM_USER_AGENT='<that browser's UA>' (the"
  echo "!! console builds the command for you)."
elif [[ -z "${BGM_USER_AGENT:-}" ]]; then
  echo
  echo "!! BGM_COOKIE is set without BGM_USER_AGENT. Use the User-Agent of the browser the"
  echo "!! cookie came from, or Bangumi may refuse the session."
fi
