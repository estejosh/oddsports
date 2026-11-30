#!/usr/bin/env bash
# Reject task branches with no commit, no code change, or uncommitted work.
# Usage: scripts/task-check.sh [branch]   (default: current branch)
#        scripts/task-check.sh --selftest
set -u
BASE=origin/main
PATHS=(crates scripts Cargo.toml Cargo.lock)

check() {
  local b=${1:-HEAD} n cur
  git rev-parse --verify -q "$b^{commit}" >/dev/null || { echo "FAIL: unknown branch $b"; return 1; }
  n=$(git rev-list --count "$BASE..$b")
  [ "$n" -gt 0 ] || { echo "FAIL: $b has no commits ahead of $BASE"; return 1; }
  [ -n "$(git diff --name-only "$BASE...$b" -- "${PATHS[@]}")" ] ||
    { echo "FAIL: $b has no change under crates/, scripts/ or Cargo.*"; return 1; }
  # worktree state only means something for the checked-out branch
  cur=$(git rev-parse --abbrev-ref HEAD)
  if [ "$b" = HEAD ] || [ "$b" = "$cur" ]; then
    d=$(git status --porcelain -- "${PATHS[@]}")
    [ -z "$d" ] || { echo "$d"; echo "FAIL: uncommitted changes under crates/, scripts/ or Cargo.* - commit them"; return 1; }
  fi
  echo "OK: $b has $n commit(s) ahead of $BASE, changes code, and leaves no uncommitted work"
}

selftest() {
  local self t rc=0
  self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
  t=$(mktemp -d) || exit 1
  trap 'rm -rf "$t"' EXIT
  git init -q --bare "$t/o.git"
  git clone -q "$t/o.git" "$t/w" 2>/dev/null
  cd "$t/w" || exit 1
  git config core.autocrlf false; git config user.email t@t; git config user.name t
  git checkout -q -b main; mkdir crates; echo a >crates/a.rs; git add .; git commit -qm base
  git push -q origin main 2>/dev/null; git fetch -q
  git checkout -q -b task
  expect() { # name want-rc
    bash "$self" >/dev/null 2>&1; local got=$?
    if [ "$got" = "$2" ]; then echo "PASS: $1"; else echo "FAIL: $1"; rc=1; fi
  }
  expect "no-commit branch rejected" 1
  echo b >>crates/a.rs; git commit -qam change
  echo c >>crates/a.rs
  expect "uncommitted tracked edit rejected" 1
  git checkout -q crates/a.rs; echo n >crates/new.rs
  expect "uncommitted untracked file rejected" 1
  rm crates/new.rs
  expect "committed crates/ change accepted" 0
  exit $rc
}

case "${1:-}" in
  --selftest) selftest ;;
  *) check "${1:-HEAD}" ;;
esac
