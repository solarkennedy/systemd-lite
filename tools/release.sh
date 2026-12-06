#!/bin/bash
# Cut a release from this machine: test, build static binaries, tag, and publish them
# as a GitHub Release. Nothing runs on GitHub; it only stores the files.
#
#   tools/release.sh 0.3.0            # the whole thing
#   tools/release.sh 0.3.0 --dry-run  # everything but commit, tag, push and publish
#   tools/release.sh 0.3.0 --no-e2e   # skip the Debian container test (needs sudo)
#
# The binaries are reproducible: anyone can check out the tag, run
# tools/build-release.sh and get the same SHA256SUMS (see the README).
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"
# the same toolchain the binaries are built with
export RUSTUP_TOOLCHAIN=$(sed -n 's/^toolchain=//p' tools/build-release.sh)
export PATH=$HOME/.cargo/bin:$PATH

version=${1:?usage: tools/release.sh VERSION [--dry-run] [--no-e2e]}
version=${version#v}
shift
dry_run=false
e2e=true
for arg in "$@"; do
    case $arg in
        --dry-run) dry_run=true ;;
        --no-e2e) e2e=false ;;
        *) echo "unknown option $arg" >&2; exit 2 ;;
    esac
done
tag=v$version
repo=solarkennedy/systemd-lite

die() { echo "release: $*" >&2; exit 1; }
step() { echo; echo "== $*"; }

step "checking the tree"
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "$version is not a version"
[ "$(git branch --show-current)" = master ] || die "not on master"
[ -z "$(git status --porcelain)" ] || die "uncommitted changes"
git fetch -q origin master
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/master)" ] || die "master differs from origin/master"
! git rev-parse -q --verify "refs/tags/$tag" >/dev/null || die "$tag exists already"
! git ls-remote --exit-code --tags origin "$tag" >/dev/null || die "$tag exists on origin"
$dry_run || gh auth status >/dev/null 2>&1 || die "gh is not logged in"

current=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
if [ "$current" != "$version" ]; then
    step "setting the version to $version (was $current)"
    if $dry_run; then
        trap 'git checkout -q Cargo.toml Cargo.lock' EXIT
    else
        trap '[ -n "$(git status --porcelain Cargo.toml Cargo.lock)" ] && echo "release: version bump left uncommitted; undo with: git checkout Cargo.toml Cargo.lock" >&2' EXIT
    fi
    sed -i "0,/^version = \".*\"/s//version = \"$version\"/" Cargo.toml
    # updates Cargo.lock's entry for us, nothing else
    cargo metadata --offline --format-version 1 >/dev/null
fi

step "tests"
if ! out=$(cargo test --locked --features linux_eventfd 2>&1); then
    echo "$out" | tail -40
    die "tests failed"
fi
echo "$out" | grep '^test result' | grep -v ' 0 passed'


tools/build-release.sh "$version"

if $e2e; then
    step "Debian container test (sudo)"
    if ! out=$(tools/e2e-debian.sh "dist/systemd-lite-amd64" 2>&1); then
        echo "$out" | tail -40
        die "container test failed"
    fi
    echo "$out" | grep -E '^  (ok|FAIL)'

fi

previous=$(git tag --list 'v*' --sort=-v:refname | grep -vxE 'v0\.[12]\.0' | head -1 || true)
notes=dist/RELEASE_NOTES.md
{
    cat <<NOTES
Static binaries for Linux, no dependencies. In a Dockerfile:

\`\`\`Dockerfile
ARG TARGETARCH
ADD --chmod=755 https://github.com/$repo/releases/download/$tag/systemd-lite-\${TARGETARCH} \\
    /usr/lib/systemd-lite/systemd-lite
RUN ln -sf /usr/lib/systemd-lite/systemd-lite /sbin/init
ENTRYPOINT ["/sbin/init"]
\`\`\`

\`\`\`
$(cat dist/SHA256SUMS)
\`\`\`

Built with Rust $(rustc --version | cut -d' ' -f2) from $(git rev-parse --short HEAD); \`tools/build-release.sh $version\` at this tag reproduces them. The arm64 binary is built but not tested.

NOTES
    if [ -n "$previous" ]; then
        echo "## Changes since $previous"
        echo
        git log --no-merges --format='- %s' "$previous..HEAD"
    else
        echo "First release of systemd-lite."
    fi
} > "$notes"

if $dry_run; then
    step "dry run: would commit, tag $tag, push and publish:"
    ls -l dist
    echo; cat "$notes"
    exit 0
fi

step "tagging $tag"
if [ -n "$(git status --porcelain Cargo.toml Cargo.lock)" ]; then
    git commit -q -m "Release $tag" Cargo.toml Cargo.lock
fi
git tag -a "$tag" -m "systemd-lite $version"
git push -q origin master "$tag"

step "publishing"
gh release create "$tag" -R "$repo" --title "systemd-lite $version" --notes-file "$notes" \
    dist/systemd-lite-amd64 dist/systemd-lite-arm64 dist/SHA256SUMS
