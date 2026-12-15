// Launches the staged embedded-frontend binary (never target/debug/tokenowl.exe,
// which `cargo test` can overwrite with a devUrl build). Set
// TOKENOWL_NATIVE_CDP_PORT to expose WebView2's CDP endpoint for automation.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const exe = resolve(root, "src-tauri/target/native/tokenowl.exe");
if (!existsSync(exe)) {
  console.error(`Native binary not found at ${exe}; run "pnpm build:native" first.`);
  process.exit(1);
}
const env = { ...process.env };
const port = process.env.TOKENOWL_NATIVE_CDP_PORT;
if (port) {
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = `--remote-debugging-port=${port}`;
  env.WEBVIEW2_USER_DATA_FOLDER ||= resolve(root, "src-tauri/target/native/webview");
}
const child = spawn(exe, [], {
  cwd: dirname(exe),
  detached: true,
  stdio: "ignore",
  env,
});
child.unref();
console.log(`Started ${exe}${port ? ` with CDP on 127.0.0.1:${port}` : ""}`);
