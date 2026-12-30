import {readFileSync} from "node:fs";
import {test} from "node:test";
import {Script} from "node:vm";

const read = name => readFileSync(new URL("../../desktop/src/" + name, import.meta.url), "utf8");
const bootstrap = read("bootstrap.js").replace("__DRAFTS__", read("drafts.js"));
const compete = read("window/registry/compete.js");

test("desktop drafts compose with loopback, signed service and secondary view probes", () => {
  const mac = readFileSync(new URL("./workspace-probe.js", import.meta.url), "utf8");
  for (const script of ["", read("probe.js"), read("service-probe.js") + mac,
    compete + read("window/registry/checks.js")]) {
    new Script(bootstrap.replace("__PROBE__", script));
  }
  new Script(bootstrap.replace("__PROBE__", read("service-probe.js") + mac + compete));
});
