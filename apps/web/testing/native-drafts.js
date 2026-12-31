import {readFileSync} from "node:fs";

const bridge = readFileSync(new URL("../../desktop/src/drafts.js", import.meta.url), "utf8");

// Run the shipped adapter with a controlled native reply queue.
export async function installDrafts(tab, snapshot) {
  await tab.send("Runtime.evaluate", {expression: "(() => {" + bridge + "})()"});
  await tab.run(initial => {
    const saved = window.saved = initial;
    window.reads = 0;
    window.calls = [];
    const staleChoice = (resolve, version) => resolve !== undefined &&
      (resolve !== saved.generation || version !== saved.draftVersion);
    window.place = async raw => {
      const {text, draftVersion, resolve, clear} = JSON.parse(raw.slice("draft:".length));
      if (text === null) {
        window.reads++;
        return structuredClone(saved);
      }
      calls.push([text, draftVersion, resolve, ...(clear ? ["clear"] : [])]);
      if (staleChoice(resolve, draftVersion)) return {...structuredClone(saved), conflict: true};
      if (draftVersion === saved.draftVersion && (!clear || saved.text === text)) {
        if (resolve !== undefined) saved.alternatives = {};
        saved.text = clear ? null : text || null;
        saved.draftVersion = String(Number(draftVersion) + 1);
        return structuredClone(saved);
      }
      if (text && !clear) {
        saved.alternatives.B = text;
        saved.generation = String(Number(saved.generation) + 1);
      }
      return {...structuredClone(saved), conflict: true};
    };
  }, snapshot);
}

export function installSessionDrafts() {
  window.checklistDrafts = {
    get: async key => sessionStorage.getItem(JSON.stringify(key)),
    set: async (key, text) => sessionStorage.setItem(JSON.stringify(key), text),
    clear: async (key, text) => {
      if (sessionStorage.getItem(JSON.stringify(key)) === text) sessionStorage.removeItem(JSON.stringify(key));
    },
  };
}
