// Copies the embedded-frontend debug binary out of Cargo's default target
// directory. `cargo test` always rebuilds binary targets (to expose
// CARGO_BIN_EXE_* to integration tests) with the default tauri.conf.json,
// which carries `devUrl = http://127.0.0.1:1420`; that rebuild overwrites
// `target/debug/tokenowl.exe` with a binary that shows a browser error page
// when Vite is not running. Native builds are staged here so tests and
// clippy can never clobber the artifact used to launch or test the app.
import { copyFileSync, mkdirSync, readFileSync, statSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const source = resolve(root, "src-tauri/target/debug/tokenowl.exe");
const staged = resolve(root, "src-tauri/target/native/tokenowl.exe");

const bytes = readFileSync(source);
if (bytes.includes(Buffer.from("127.0.0.1:1420"))) {
  console.error(
    "refusing to stage: the built binary still embeds devUrl 127.0.0.1:1420; " +
      "build it with `pnpm build:native` (tauri.native.conf.json clears devUrl)",
  );
  process.exit(1);
}
mkdirSync(dirname(staged), { recursive: true });
copyFileSync(source, staged);
console.log(`Staged embedded-frontend binary: ${staged} (${statSync(staged).size} bytes)`);
