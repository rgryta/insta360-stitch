#!/usr/bin/env bash
# Makes the npm packages from the Node.js modules and the WebAssembly file (bindings/web) that the release workflow built.
# It does not publish them.
# Usage (from the repository root): scripts/pack-npm.sh <artifacts folder> <output folder>
# The artifacts folder contains the node-* folders. Run scripts/third-party-licenses.py before: the packages
# have its file. This script changes bindings/node and bindings/web, thus use it in CI only.
set -euo pipefail

# Node gives the full paths, also on Windows, where the paths of Git Bash (/c/...) do not work for Node.
artifacts=$(node -p 'require("path").resolve(process.argv[1])' "$1")
mkdir -p "$2"
out=$(node -p 'require("path").resolve(process.argv[1])' "$2")
cd bindings/node

# Each npm/<platform> folder is one package with one .node file. napi copies each .node file into its folder.
# napi adds the folder to its working directory, thus it must be a relative path.
npx napi artifacts -d "$(node -p 'require("path").relative(process.cwd(), process.argv[1])' "$artifacts")"
# The files of the repository have the version 0.0.0.
version=$(grep -m1 '^version' ../../Cargo.toml | cut -d'"' -f2)
npm pkg set "version=$version"
# Each package has the licenses and the third-party notices (the OpenCV license asks for them).
notices=(LICENSE-MIT LICENSE-APACHE LICENSE-THIRD-PARTY.txt NOTICE)
add_notices() {
  for f in "${notices[@]}"; do
    cp "../../$f" "$1"
    (cd "$1" && npm pkg set "files[]=$f")
  done
}
for dir in npm/*/; do
  [ -n "$(find "$dir" -name '*.node')" ] || { echo "no Node.js module for $dir"; exit 1; }
  add_notices "$dir"
  (cd "$dir" && npm pkg set "version=$version")
  name=$(node -p "require('./${dir}package.json').name")
  # The main package finds its platform package through optionalDependencies. npm installs only the one that agrees
  # with the os and cpu of the computer. The packages are not in the registry yet, thus package.json does not list them.
  npm pkg set "optionalDependencies.$name=$version"
  (cd "$dir" && npm pack --pack-destination "$out")
done
add_notices .
# The page of the package on npm shows this file.
cp ../../README.md .
npm pack --pack-destination "$out"

# The package for browsers.
cd ../web
[ -f insta360-stitch.wasm ] || { echo "no insta360-stitch.wasm"; exit 1; }
npm pkg set "version=$version"
add_notices .
cp ../../README.md .
npm pack --pack-destination "$out"
