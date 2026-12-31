#!/usr/bin/env bash
# Checks that all the package files have the version of a release. tag.yml and release.yml use it.
# Usage (from the repository root): scripts/check-version.sh <version, for example 0.0.1-rc.1>
set -euo pipefail

version=$1
# PEP 440 writes 0.0.1-rc.1 as 0.0.1rc1.
pep440=$(echo "$version" | sed -E 's/-(a|b|rc)\.?([0-9]+)$/\1\2/')
fail=0
check() { [ "$2" = "$3" ] || { echo "::error::$1 has version $2, the tag needs $3"; fail=1; }; }
check Cargo.toml "$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)" "$version"
check "Cargo.toml (insta360-stitch dependency)" "$(grep -m1 '^insta360-stitch = ' Cargo.toml | sed -E 's/.*version = "([^"]*)".*/\1/')" "$version"
check bindings/python/pyproject.toml "$(grep -m1 '^version' bindings/python/pyproject.toml | cut -d'"' -f2)" "$pep440"
check bindings/python/uv.lock "$(grep -A1 '^name = "insta360-stitch"' bindings/python/uv.lock | sed -n 's/^version = "\(.*\)"/\1/p' | tr -d '\r')" "$pep440"
for f in bindings/node/package.json bindings/node/package-lock.json bindings/node/npm/*/package.json; do
  check "$f" "$(node -p "require('./$f').version")" "$version"
done
check "bindings/node/package-lock.json (packages)" "$(node -p "require('./bindings/node/package-lock.json').packages[''].version")" "$version"
# publish-crates uses --locked: an old Cargo.lock would stop it after the other registries have the release.
cargo metadata --locked --format-version 1 >/dev/null || { echo "::error::Cargo.lock is not up to date"; fail=1; }
exit $fail
