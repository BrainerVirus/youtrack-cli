#!/usr/bin/env bash
# Prints the release notes of a tag: its CHANGELOG.md section (a candidate's is Unreleased), the commits since
# the release before it, and how to install and verify.
#   notes.sh <tag>
set -euo pipefail

tag=$1 version=${1#v}
cd "$(dirname "$0")/../.."
# A candidate has no section of its own: what it will be is under Unreleased.
heading=$version
if ! grep -qF "## [$version]" CHANGELOG.md; then
  case $tag in
  *-*) heading=Unreleased ;;
  *)
    echo "CHANGELOG.md has no section for $version: rename Unreleased before the tag" >&2
    exit 1
    ;;
  esac
fi
awk -v v="$heading" '
  index($0, "## [" v "]") == 1 { on = 1; next }
  on && /^## \[/ { exit }
  on { print }
' CHANGELOG.md | sed -E "s#\]\((docs/[^)]*)\)#](https://github.com/BrainerVirus/youtrack-cli/blob/$tag/\1)#g" # A release page has no folder.

# A stable release lists everything since the last stable one, a candidate
# everything since the tag before it.
match=(--match 'v*')
case $tag in *-*) ;; *) match+=(--exclude '*-*') ;; esac
previous=$(git describe --tags --abbrev=0 "${match[@]}" "$tag^" 2>/dev/null || true)
commits=$(git log --no-merges --format='%H %s' "${previous:+$previous..}$tag")
section() {
  local lines
  lines=$(printf '%s\n' "$commits" | grep -E "$2" | grep -vE "${3:-^$}" | sort -k2 | sed 's/^/* /' || true)
  if [ -n "$lines" ]; then printf '### %s\n%s\n' "$1" "$lines"; fi
}
type() { printf '^[0-9a-f]+ (%s)(\\(.+\\))?!?:' "$1"; }
printf '\n## Changelog\n'
section Features "$(type feat)"
section 'Bug fixes' "$(type fix)"
section Performance "$(type perf)"
section 'Other changes' '^[0-9a-f]+ ' "$(type 'feat|fix|perf|docs|test|chore|ci|style')"

cat <<EOF

Install or upgrade: \`ytrack upgrade\`, or see [docs/install.md](https://github.com/BrainerVirus/youtrack-cli/blob/main/docs/install.md) for \`install.sh\`, \`install.ps1\` and other installs.

Verify a download: \`sha256sum --check --ignore-missing ytrack_${version}_checksums.txt\`.
The checksums file is signed with cosign keyless by this repository's release workflow:

\`\`\`sh
cosign verify-blob --bundle ytrack_${version}_checksums.txt.sigstore.json \\
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \\
  --certificate-identity https://github.com/BrainerVirus/youtrack-cli/.github/workflows/release.yml@refs/tags/$tag \\
  ytrack_${version}_checksums.txt
\`\`\`
EOF
