#!/usr/bin/env bash
# Build a committed snapshot, verify its artifacts, and package it for EC2.
# This script never uploads files, changes a service, or reads deployment secrets.
set -euo pipefail

usage() {
  cat <<'HELP'
Usage: tools/release-al2023.sh [--ref COMMIT] [--name RELEASE] [--output DIRECTORY]

  --ref      Git revision to build (default: HEAD; working-tree edits are excluded)
  --name     Release directory/archive name (default: vogon-rust-SHORTSHA-UTCSTAMP)
  --output   Parent directory for releases (default: REPOSITORY/target/releases)

Requires bash, git, Docker with buildx, tar, sha256sum, cmp, and mktemp.
Build logs and verified files remain in the release directory. Existing releases
are never overwritten. No upload, publication, or production commands are run.
HELP
}
fail() { echo "ERROR: $*" >&2; exit 1; }
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
ref=HEAD
name=
output="$repo/target/releases"
while (($#)); do
  case "$1" in
    --ref|--name|--output)
      (($# >= 2)) || fail "Missing value for $1"
      case "$1" in
        --ref) ref=$2 ;;
        --name) name=$2 ;;
        --output) output=$2 ;;
      esac
      shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; fail "Unknown argument: $1" ;;
  esac
done
for tool in git docker tar sha256sum cmp mktemp grep date install find sort xargs cp; do
  command -v "$tool" >/dev/null || fail "Required command not found: $tool"
done
revision=$(git -C "$repo" rev-parse --verify --end-of-options "${ref}^{commit}")
short=$(git -C "$repo" rev-parse --short=12 "$revision")
name=${name:-vogon-rust-$short-$(date -u +%Y%m%dT%H%M%SZ)}
[[ $name =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,95}$ ]] || fail "Invalid release name"
# Buildx's output specification uses commas as delimiters.
[[ $output != *,* ]] || fail "Output directory cannot contain a comma"
docker info >/dev/null
docker buildx version >/dev/null
mkdir -p -- "$output"
output=$(cd -- "$output" && pwd)
release="$output/$name"
mkdir -- "$release" || fail "Release already exists: $release"
work=$(mktemp -d "$release/.work-XXXXXXXX")
cleanup() { rm -rf -- "$work"; }
trap cleanup EXIT
mkdir -- "$work/source" "$work/unpacked"
printf 'Building commit %s\nRelease: %s\nLog: %s/build.log\n' "$revision" "$release" "$release"
# Only committed files enter the context, regardless of staged/untracked edits.
git -C "$repo" archive "$revision" | tar -xf - -C "$work/source"
if ! docker buildx build --platform linux/amd64 \
  --file "$work/source/Dockerfile.al2023" \
  --build-arg "SOURCE_REVISION=$revision" \
  --target artifacts --output "type=local,dest=$release/files" \
  "$work/source" > "$release/build.log" 2>&1; then
  fail "Build failed; see $release/build.log"
fi
files="$release/files"
archive="$files/vogon-rust-al2023-x86_64.tar.gz"
for file in vogon-gateway vogon-echo-turn-service SHA256SUMS BUILD-INFO vogon-rust-al2023-x86_64.tar.gz; do
  [[ -s "$files/$file" ]] || fail "Missing or empty build output: $file"
done
# Confirm the builder really used the requested revision, not a stale export.
if ! grep -Fxq "source_revision=$revision" "$files/BUILD-INFO"; then
  fail "Build metadata does not match requested commit"
fi
(cd -- "$files" && sha256sum -c SHA256SUMS) > "$release/verification.log" 2>&1
# Verify the archive that will actually be deployed, as well as loose outputs.
tar -xzf "$archive" -C "$work/unpacked"
(cd -- "$work/unpacked" && sha256sum -c SHA256SUMS) >> "$release/verification.log" 2>&1
for file in vogon-gateway vogon-echo-turn-service SHA256SUMS BUILD-INFO; do
  cmp -- "$files/$file" "$work/unpacked/$file" || fail "Archive/export mismatch: $file"
done
# The installer is release tooling, bundled separately from the committed binary
# snapshot. Its exact bytes, metadata and all archive files are checksummed.
install -m 755 "$repo/deploy/al2023/install-release.sh" "$work/unpacked/install-release.sh"
printf 'release=%s\nsource_revision=%s\n' "$name" "$revision" > "$work/unpacked/RELEASE-INFO"
(cd -- "$work/unpacked" && find . -type f ! -name SHA256SUMS -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS)
(cd -- "$work/unpacked" && sha256sum -c SHA256SUMS) >> "$release/verification.log" 2>&1
tar -czf "$release/$name.tar.gz" -C "$work/unpacked" .
# Keep loose outputs identical to the final package, with no stale nested archive.
rm -- "$archive"
cp -a "$work/unpacked/." "$files/"
(cd -- "$release" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
# Marker is written only after every verification step succeeds.
printf 'source_revision=%s\nrelease=%s\n' "$revision" "$name" > "$release/READY"
printf '\nRelease verified. Copy these two files to EC2:\n  %s/%s.tar.gz\n  %s/%s.tar.gz.sha256\n' "$release" "$name" "$release" "$name"
printf '\nGateway checksum:\n'
(cd -- "$files" && sha256sum vogon-gateway)
printf '\nOn EC2: extract the archive, then sudo bash install-release.sh --activate (after draining calls).\n'
printf '\nServer installation: %s/deploy/al2023/INSTALL.md\n' "$repo"
