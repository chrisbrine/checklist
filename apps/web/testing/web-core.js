/* Test-only loader for the newest built WebAssembly package; never part of the web release inventory. */
import {existsSync, readFileSync, readdirSync, statSync} from "node:fs";
import {join, resolve} from "node:path";
import {fileURLToPath, pathToFileURL} from "node:url";

/** The newest package from apps/web/build.sh, or CHECKLIST_WEB_PACKAGE when set. */
export function packageDirectory() {
  if (process.env.CHECKLIST_WEB_PACKAGE) return process.env.CHECKLIST_WEB_PACKAGE;
  const server = resolve(fileURLToPath(new URL("../../../server", import.meta.url)));
  const target = resolve(server, process.env.CARGO_TARGET_DIR ?? "target");
  const root = join(target, "wasm32-unknown-unknown", "web-packages");
  if (!existsSync(root)) return null;
  const built = readdirSync(root).filter(name => !name.startsWith(".")).map(name => join(root, name))
    .filter(directory => existsSync(join(directory, "checklist_web_core.js")));
  return built.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0] ?? null;
}

/** `{core, skip}`: the initialized core, or a skip reason when no package was built. */
export async function loadWebCore() {
  const directory = packageDirectory();
  if (!directory) return {core: null, skip: "run apps/web/build.sh first to produce the WebAssembly package"};
  const core = await import(pathToFileURL(join(directory, "checklist_web_core.js")).href);
  core.initSync({module: readFileSync(join(directory, "checklist_web_core_bg.wasm"))});
  return {core, skip: false};
}
