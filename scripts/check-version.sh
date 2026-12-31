#!/usr/bin/env bash
# Checks that Cargo.toml has the version of a release, and that Cargo.lock agrees. The other packages take the version from
# Cargo.toml. tag.yml and release.yml use it.
# Usage (from the repository root): scripts/check-version.sh <version, for example 0.0.1-rc.1>
set -euo pipefail

version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
[ "$version" = "$1" ] || { echo "::error::Cargo.toml has version $version, the tag needs $1"; exit 1; }
# publish-crates uses --locked: an old Cargo.lock would stop it after the other registries have the release.
cargo metadata --locked --format-version 1 >/dev/null || { echo "::error::Cargo.lock is not up to date"; exit 1; }
