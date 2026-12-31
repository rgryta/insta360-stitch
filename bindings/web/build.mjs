// Builds insta360-stitch.wasm. Rust needs the target: `rustup target add wasm32-unknown-unknown`.
import { execFileSync } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import { join } from 'node:path';

const cargo = (args, stdio) => execFileSync('cargo', args, { cwd: import.meta.dirname, stdio, maxBuffer: 1 << 28 });
const target = 'wasm32-unknown-unknown';
cargo(['build', '--release', '--locked', '--target', target], 'inherit');
const { target_directory: folder } = JSON.parse(cargo(['metadata', '--format-version=1', '--no-deps', '--locked']));
copyFileSync(join(folder, target, 'release', 'insta360_stitch_web.wasm'), join(import.meta.dirname, 'insta360-stitch.wasm'));
