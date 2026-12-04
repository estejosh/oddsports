#!/usr/bin/env bash
set -euo pipefail

if [[ ${1:-} == --selftest ]]; then
    script=$(cd -- "$(dirname -- "$0")" && pwd)/$(basename -- "$0")
    tmp=$(mktemp -d)
    trap 'rm -rf -- "$tmp"' EXIT
    git -C "$tmp" init -q
    git -C "$tmp" config user.name "Task check selftest"
    git -C "$tmp" config user.email "selftest@example.invalid"
    mkdir -p "$tmp/crates"
    printf "base\n" > "$tmp/crates/example"
    git -C "$tmp" add crates/example
    git -C "$tmp" commit -qm base
    git -C "$tmp" update-ref refs/remotes/origin/main HEAD
    if (cd "$tmp" && "$script" >/dev/null 2>&1); then exit 1; fi
    printf "PASS no-commit branch rejected\n"
    printf "committed\n" >> "$tmp/crates/example"
    git -C "$tmp" add crates/example
    git -C "$tmp" commit -qm change
    printf "uncommitted\n" >> "$tmp/crates/example"
    if (cd "$tmp" && "$script" >/dev/null 2>&1); then exit 1; fi
    printf "PASS uncommitted tracked edit rejected\n"
    git -C "$tmp" restore crates/example
    printf "untracked\n" > "$tmp/crates/new"
    if (cd "$tmp" && "$script" >/dev/null 2>&1); then exit 1; fi
    printf "PASS uncommitted untracked file under crates/ rejected\n"
    rm -- "$tmp/crates/new"
    if ! (cd "$tmp" && "$script" >/dev/null 2>&1); then exit 1; fi
    printf "PASS committed crates/ change accepted\n"
    exit 0
fi

if (( $# > 1 )); then
    printf "Usage: %s [branch|--selftest]\n" "$0" >&2
    exit 2
fi
branch=${1:-HEAD}
git rev-parse --verify --quiet "${branch}^{commit}" >/dev/null || { printf "Unknown branch or commit: %s\n" "$branch" >&2; exit 1; }
git rev-parse --verify --quiet "origin/main^{commit}" >/dev/null || { printf "Missing origin/main\n" >&2; exit 1; }
count=$(git rev-list --count "origin/main..$branch")
if (( count == 0 )); then
    printf "%s: no commits ahead of origin/main\n" "$branch" >&2
    exit 1
fi
paths=(crates/ scripts/ Cargo.toml Cargo.lock)
if git diff --quiet origin/main "$branch" -- "${paths[@]}"; then
    printf "%s: no change under crates/, scripts/ or Cargo.*\n" "$branch" >&2
    exit 1
fi
status=$(git status --porcelain=v1 --untracked-files=all -- "${paths[@]}")
if [[ -n $status ]]; then
    printf "%s\n" "$status" >&2
    printf "uncommitted changes under crates/, scripts/ or Cargo.* - commit them\n" >&2
    exit 1
fi
printf "OK: %s has %s commit(s) ahead of origin/main, changes code, and leaves no uncommitted work\n" "$branch" "$count"
