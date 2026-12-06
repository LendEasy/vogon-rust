#!/usr/bin/env bash
# Install a verified, prebuilt AL2023 release; no compiler or live secrets bundled.
set -euo pipefail
fail() { echo "ERROR: $*" >&2; exit 1; }
usage() {
  cat <<'HELP'
Usage: sudo bash install-release.sh [--activate] [--root /opt/vogon-rust]
       [--service vogon-rust.service] [--env /etc/vogon-rust/gateway.env]
       [--health-url http://127.0.0.1:8010/ready?mode=twilio]

Default: verify, install into releases/<release>, and run --check as codelexin.
--activate additionally switches current and restarts the existing service.
Pause new calls and drain active calls before using --activate.
If activation/readiness fails, restore the previous release and service state.
Existing configuration, runtime dependencies and recording storage are preserved.
HELP
}
root=/opt/vogon-rust
service=vogon-rust.service
env_file=/etc/vogon-rust/gateway.env
health_url='http://127.0.0.1:8010/ready?mode=twilio'
activate=false
while (($#)); do
  case "$1" in
    --activate) activate=true; shift ;;
    --root|--service|--env|--health-url)
      (($# >= 2)) || fail "Missing value for $1"
      case "$1" in
        --root) root=$2 ;;
        --service) service=$2 ;;
        --env) env_file=$2 ;;
        --health-url) health_url=$2 ;;
      esac
      shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) fail "Unknown argument: $1" ;;
  esac
done
[[ $(id -u) == 0 ]] || fail "Run with sudo bash install-release.sh (and the desired options)"
[[ $root == /* && $root != / && $env_file == /* ]] || fail "Use absolute installation/configuration paths"
[[ $service =~ ^[A-Za-z0-9_.@-]+\.service$ ]] || fail "Invalid service name"
[[ $(uname -m) == x86_64 ]] || fail "This package requires x86_64"
id codelexin >/dev/null || fail "The codelexin service user must already exist"
for tool in sudo sha256sum install readlink mktemp flock; do
  command -v "$tool" >/dev/null || fail "Missing command: $tool"
done
bundle=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
[[ -f $bundle/RELEASE-INFO && -f $bundle/SHA256SUMS ]] || fail "Run the installer from the extracted release"
release=$(sed -n 's/^release=//p' "$bundle/RELEASE-INFO")
[[ $release =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$ ]] || fail "Invalid release identity"
# Validate manifest paths before privileged copying. Never follow package symlinks.
while read -r hash relative; do
  [[ $hash =~ ^[a-f0-9]{64}$ && $relative != /* && $relative != *..* && $relative != *\\* ]] || fail "Invalid checksum entry"
  [[ $relative =~ ^[A-Za-z0-9_./-]+$ ]] || fail "Invalid artifact filename"
  [[ -f $bundle/$relative && ! -L $bundle/$relative ]] || fail "Missing or symlinked artifact: $relative"
  resolved=$(readlink -f -- "$bundle/$relative")
  [[ $resolved == "$bundle/"* ]] || fail "Artifact escapes release directory"
done < "$bundle/SHA256SUMS"
(cd -- "$bundle" && sha256sum -c SHA256SUMS)
for required in vogon-gateway vogon-echo-turn-service BUILD-INFO RELEASE-INFO install-release.sh; do
  grep -Eq "^[a-f0-9]{64}  (\./)?${required}$" "$bundle/SHA256SUMS" || fail "Unchecksummed required file: $required"
done
install -d -o root -g root -m 755 "$root" "$root/releases"
exec 9> "$root/.release.lock"
flock -n 9 || fail "Another release installation is running"
destination="$root/releases/$release"
if [[ -e $destination ]]; then
  cmp -- "$bundle/SHA256SUMS" "$destination/SHA256SUMS" || fail "Existing release has different contents"
  (cd -- "$destination" && sha256sum -c SHA256SUMS)
else
  staging=$(mktemp -d "$root/releases/.staging-XXXXXXXX")
  trap 'if [[ -n ${staging:-} ]]; then rm -rf -- "$staging"; fi' EXIT
  chmod 755 "$staging"
  while read -r hash relative; do
    install -D -o root -g root -m 644 "$bundle/$relative" "$staging/$relative"
  done < "$bundle/SHA256SUMS"
  install -o root -g root -m 644 "$bundle/SHA256SUMS" "$staging/SHA256SUMS"
  chmod 755 "$staging/vogon-gateway" "$staging/vogon-echo-turn-service" "$staging/install-release.sh"
  mv -- "$staging" "$destination"
  staging=
fi
# Root owns releases; the service user needs read/execute, not ownership of binaries.
sudo -u codelexin test -r "$env_file"
pythonpath=$(sudo -u codelexin "$root/venv/bin/python" -c 'import sysconfig; print(sysconfig.get_path("purelib"))')
(cd -- "$destination" && sudo -u codelexin env \
  "PYTHONPATH=$pythonpath" OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 \
  "$destination/vogon-gateway" --check --env "$env_file")
printf 'Verified and installed: %s\n' "$destination"
if ! $activate; then
  echo 'Not activated. Drain calls, then rerun with --activate.'
  exit 0
fi
[[ $(systemctl show "$service" -p User --value) == codelexin ]] || fail "Service must run as codelexin"
exec_start=$(systemctl show "$service" -p ExecStart --value)
[[ $exec_start == *"$root/current/vogon-gateway"* ]] || fail "Service ExecStart must use $root/current/vogon-gateway"
[[ -L $root/current && -x $root/current/vogon-gateway ]] || fail "An existing current release is required for safe rollback"
previous=$(readlink -f -- "$root/current")
if [[ $previous == "$destination" ]]; then
  echo 'This release is already current; rollback history and service are unchanged.'
  exit 0
fi
was_active=false
if systemctl is-active --quiet "$service"; then was_active=true; fi
printf '%s\n' "$previous" > "$root/previous-release.txt"
rollback() {
  trap - ERR INT TERM
  set +e
  echo "Activation failed; restoring $previous" >&2
  systemctl stop "$service"
  ln -sfnT -- "$previous" "$root/current"
  if $was_active; then systemctl start "$service"; fi
  echo "Check systemctl status $service and its journal before resuming calls." >&2
  exit 1
}
trap rollback ERR INT TERM
systemctl stop "$service"
ln -sfnT -- "$destination" "$root/current"
systemctl start "$service"
ready=false
for attempt in {1..30}; do
  if body=$(curl --fail --silent --show-error --max-time 3 "$health_url") && \
     printf '%s' "$body" | sudo -u codelexin "$root/venv/bin/python" -c \
       'import json,sys; sys.exit(0 if json.load(sys.stdin).get("ready") is True else 1)'; then
    ready=true
    break
  fi
  sleep 2
done
$ready || rollback
trap - ERR INT TERM
printf 'Active release: %s\nPrevious release: %s\n' "$destination" "$previous"
echo 'Readiness passed. Run a test call and verify recording playback before resuming traffic.'
