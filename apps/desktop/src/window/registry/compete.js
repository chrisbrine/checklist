const competing = ["composer", 'note:["desktop-smoke","cross-view",null,null,null]', "1", "body"];
const legacy = ["strip-note:task:51f50efac6b1b2b7b9ea1b463876fdee9895b9cdc869984d27cda0a25bb8030c", "body"];
const versions = window.checklistDrafts;
const marker = which => ["probe", "compete", "1", which];
const boundary = async which => {
  const end = Date.now() + 9000;
  while (!(await versions.get(marker(which)))) {
    if (Date.now() > end) throw new Error("Competing view did not reach " + which);
    await new Promise(done => setTimeout(done, 25));
  }
};
if (__PHASE__ === 0) {
  if (await versions.get(competing, legacy) !== "Imported draft") throw new Error("Primary import");
  await place("smoke-receipt");
  await boundary("loaded");
  await versions.set(competing, "Newer A");
  await versions.set(marker("saved"), "yes");
} else if (__PHASE__ === 1) {
  if (await versions.get(competing, legacy) !== "Imported draft") throw new Error("Secondary import");
  await versions.set(marker("loaded"), "yes");
  await boundary("saved");
  for (const attempt of [() => versions.set(competing, "Local B"), () => versions.set(competing, ""),
    () => versions.clear(competing, "Newer A")]) {
    const rejected = await attempt().then(() => false, e => e.conflict?.text === "Newer A");
    if (!rejected) throw new Error("Stale draft was accepted");
  }
} else if (__PHASE__ === 2) {
  const snapshot = await versions.read(competing);
  if (snapshot.text !== "Newer A" || !Object.values(snapshot.alternatives).includes("Local B")) {
    throw new Error("Conflict did not survive reopen");
  }
  await versions.resolve(competing, "Merged", snapshot);
  if (await versions.get(competing) !== "Merged") throw new Error("Draft resolution");
}
