set shell := ["bash", "-uc"]

[private]
default:
    @just --list

# Show the next release (version, bump and notes) without changing anything
release-plan:
    @git checkout main
    @git pull --tags -f
    @just _vesnik plan

# Release main: vesnik picks the version and writes the notes, and you accept or change them
release:
    @git checkout main
    @git pull --tags -f
    @just _publish-release
    @just _open "https://github.com/mailersend/mailersend-cli/actions/workflows/release.yml"

# Release main as a patch version
hotfix-release:
    @git checkout main
    @git pull --tags -f
    @just _publish-release --bump patch
    @just _open "https://github.com/mailersend/mailersend-cli/actions/workflows/release.yml"

# --- Internal helpers ----------------------------------------------------------------

# Run vesnik from PATH or the Nix dev shell.
[private]
_vesnik +args:
    #!/usr/bin/env bash
    set -uo pipefail
    if command -v vesnik >/dev/null 2>&1; then
        exec vesnik {{ args }}
    elif command -v nix >/dev/null 2>&1; then
        exec nix develop --command vesnik {{ args }}
    fi
    echo "vesnik not found: install it or use the Nix dev shell (nix develop)." >&2
    exit 1

# Release with vesnik, or by hand only when neither vesnik nor Nix is installed.
[private]
_publish-release *flags:
    #!/usr/bin/env bash
    # vesnik bumps Cargo.toml, commits, tags, pushes and publishes the GitHub Release.
    # The tag push starts release.yml, which builds and uploads the binaries.
    # VESNIK_YES=1 skips vesnik's review.
    set -uo pipefail
    if command -v vesnik >/dev/null 2>&1 || command -v nix >/dev/null 2>&1; then
        review=""
        if [ "${VESNIK_YES:-}" = 1 ]; then review="--yes"; fi
        just _vesnik release {{ flags }} $review
        case $? in
            0) exit 0 ;;
            3) echo "Release aborted; nothing was tagged." >&2; exit 1 ;;
            4) echo "The tag is pushed but the GitHub Release failed. Run: vesnik renote <tag>, then re-run the failed jobs of release.yml." >&2; exit 1 ;;
            # Includes a model failure, which .vesnik.yaml stops on (ai.on_error: fail),
            # so an empty-notes manual release must not follow.
            *) echo "vesnik failed before tagging; nothing was released. Fix the error above and run the release again." >&2; exit 1 ;;
        esac
    fi
    just _manual-release

# The release without vesnik (neither vesnik nor Nix installed): the same commit, tag and empty GitHub Release.
[private]
_manual-release:
    #!/usr/bin/env bash
    set -euo pipefail
    echo "> Latest version:"
    git tag -l 'v*' --sort=-v:refname | head -n 1
    echo "> New version (e.g. v2.1.0):"
    read -r VERSION
    if ! [[ "$VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
        echo "$VERSION is not a version such as v2.1.0" >&2
        exit 1
    fi
    # cargo-dist refuses a tag that doesn't match Cargo.toml, so bump it in the tagged commit.
    awk -v v="${VERSION#v}" '!done && /^version = "/ { print "version = \"" v "\""; done = 1; next } 1' Cargo.toml > Cargo.toml.new
    mv Cargo.toml.new Cargo.toml
    if command -v cargo >/dev/null 2>&1; then
        cargo update --workspace --offline
    else
        nix develop --command cargo update --workspace --offline
    fi
    git commit -m "chore(release): $VERSION" Cargo.toml Cargo.lock
    git tag -a "$VERSION" -m "$VERSION"
    git push --atomic origin main "$VERSION"
    # No --generate-notes: it copies PR titles, which carry internal ticket keys.
    gh release create "$VERSION" --verify-tag --title "$VERSION" --notes ""
    echo "Add the release notes: vesnik renote $VERSION"

[private]
_open url:
    @if [ "$(uname -s)" = "Darwin" ]; then open "{{ url }}"; elif command -v xdg-open >/dev/null 2>&1; then xdg-open "{{ url }}"; else echo "{{ url }}"; fi
