# Development

The core and the CLI need Rust 1.91 or later, the viewer needs Rust 1.95 or later. On Linux, the viewer also needs the
development files of ALSA (`libasound2-dev` on Debian and Ubuntu). Run these commands from the root of the repository:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test -p insta360-stitch -p insta360-stitch-cli -p insta360-stitch-viewer -p insta360-stitch-jni --locked
(cd bindings/node && npm ci && npm run build && npm test)
(cd bindings/web && npm run build && npm test)
(cd bindings/python && uv run pytest)
```

The package for browsers (`bindings/web`) needs Node.js 20.11 or later and the Rust target `wasm32-unknown-unknown`
(`rustup target add wasm32-unknown-unknown`).

CI runs the same commands. It runs the Node.js tests on Node.js 26 (the active LTS) and 18 (the lowest version that the
package supports). It runs the Python tests on Python 3.12 and on the free-threaded Python 3.14t
(`uv run --python 3.14t pytest`). The video tests of the CLI and the viewer need `ffmpeg` and `ffprobe`, and some tests need a GPU.
Without them, these tests do not run, and the output of `cargo test` has a line `SKIPPED` for each of them. If you set
`INSTA360_EXPECT_FFMPEG`, `INSTA360_EXPECT_GPU` or `INSTA360_EXPECT_REAL_GPU` (a GPU that is not a software adapter),
such a test fails. CI sets the variables of the tools that its computers have.

For the Kotlin and Java library (`bindings/kotlin`), install JDK 25: the Gradle daemon must run on Java 25
(`gradle/gradle-daemon-jvm.properties`). `./gradlew jvmTest` builds the bridge crate with cargo, then runs the JVM
tests. Gradle does not download Java 25 for you. The JVM tests do not need the Android SDK:

```sh
cd bindings/kotlin && ./gradlew jvmTest
```

For the Android part, Gradle needs the Android SDK (`sdk.dir` in `bindings/kotlin/local.properties`, or
`ANDROID_HOME`) with the platform `android-37.0`, the NDK 30.0.16248370 (`ANDROID_NDK_HOME`) and
`cargo install --locked cargo-ndk@4.1.2`. Gradle then builds the JNI libraries with cargo-ndk. To use libraries that you
built before, give `-Pinsta360.androidJniDir=<folder>` (it holds `<abi>/libinsta360_stitch_jni.so`). The common tests run in an
Android 16 emulator or on a phone:

```sh
cd bindings/kotlin && ./gradlew connectedAndroidDeviceTest
```

The iOS tests run only on macOS: `./gradlew iosSimulatorArm64Test`. To use iOS libraries that you built before, give
`-Pinsta360.iosNativeDir=<folder>` (it holds `<rust target>/libinsta360_stitch_jni.a`).

## Web page

`site/` is a page that opens a photo or a video in the browser, with the package of `bindings/web`. To see it on your computer, build the
package, copy `index.js` and `insta360-stitch.wasm` from `bindings/web` to `site/pkg/`, and start a web server:
`python -m http.server --directory site`. A file of the page does not work without a server.

The `Pages` workflow puts the page on GitHub Pages with the package from npm. The `Release` workflow starts it. After a
change to `site/` only, start it manually: `gh workflow run pages.yml --ref main`.

## Camera files for the tests

Some tests of the Node.js, Python and Kotlin packages need real camera files. These tests read the files from the
folder in `INSTA360_FIXTURES`. If you do not set `INSTA360_FIXTURES`, the tests do not run. The Rust tests use only
the small files in the repository.

## CI

- A pull request to `main` runs CI. A pull request that changes only Markdown files, `docs/` or `training/` does not run CI.
  The `Training` workflow tests `training/`.
- A pull request from a fork runs CI only after the maintainer approves the run.
- The Android and iOS tests do not run for a pull request. They run in the `Release` workflow, and when you start the
  `Kotlin` workflow manually.

## Release

1. Start the `Release` workflow on `main`: `gh workflow run release.yml --ref main`. It builds and tests all the packages
   and publishes nothing. Continue only when it is good: after step 3, a failure can cost the version number.
2. Change the version in the root `Cargo.toml` (`version`, and the version of the `insta360-stitch` dependency). Then run
   `cargo check`, which changes the versions in `Cargo.lock`, and commit that file too.
3. Merge the change to `main`. The `Tag` workflow then makes the tag `v<version>` and starts the `Release` workflow.
   It makes no tag if a version is different (`scripts/check-version.sh`).
4. The `Release` workflow puts the licences of all the Rust crates into the binary packages
   (`scripts/third-party-licenses.py`, which stops for a licence that it does not know). When all the builds and tests are
   good, it waits for the approval of the maintainer: "Review deployments" on the page of the run, for `release`.
5. After the approval, it publishes to PyPI, npm, crates.io and Maven Central, and makes a GitHub release. Then it starts
   the `Pages` workflow.

npm accepts a new package name from the workflow only after a first version is there. Publish that version manually, then set
the trusted publisher of the package on npmjs.com (`release.yml`, environment `release`). Set it less than 2 days before the
release: npm removes a new trusted publisher that did not publish in that time.

The documentation and the code comments use Simplified Technical English (ASD-STE100).

### After a release that failed

The jobs that publish start only after all the builds and tests are good. Thus, a failure before them publishes nothing.
If one of these jobs fails, a registry can have the version, or only a part of its packages, and a different registry
can have nothing. Look at the four registries before you continue.

- **No change is necessary** (for example, a network error): run the failed jobs again, with "Re-run failed jobs" on the
  page of the run or with `gh run rerun <run id> --failed`. GitHub permits this for 30 days. The jobs use the same commit,
  and they skip the files, packages and crates that the registry has. If `publish-maven` failed, wait 30 minutes first:
  Maven Central shows a new version only after 10 to 30 minutes, and it refuses the same version a second time.
- **A change is necessary**: merge the change, then release the next version. Do this also when no registry has a part of
  the version: a rule of the repository does not permit to move or delete a `v*` tag.
- **The `Tag` workflow made the tag, but the `Release` workflow did not start**: start it with
  `gh workflow run release.yml --ref v<version>`.

A version number that a registry has cannot be used again: PyPI and npm refuse it also after you delete the version, and
crates.io and Maven Central do not delete or replace a version. Only the GitHub release can be deleted and made again.

## Contributing

To add support for a different camera or lens accessory, two files are necessary:

1. A photo from that camera or with that accessory.
2. The same photo, exported from Insta360 Studio.

These files let us measure the field of view and examine the stitch.
