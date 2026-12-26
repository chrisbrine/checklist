#!/usr/bin/env bash
# Run with /shared/bin/fleet-task -- bash .../browser_requests/legacy.sh
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ref=48978275
pin=$(git show "$ref:apps/macos/Bundle/WebApp.sha256")
export CHECKLIST_WEB_PACKAGE="$PWD/server/target/wasm32-unknown-unknown/web-packages/$pin"
test -s "$CHECKLIST_WEB_PACKAGE/checklist_web_core_bg.wasm"
git archive "$ref" apps/web | tar -x -C "${TMPDIR:?}"
cd "$TMPDIR/apps/web"
# Keep the archived App, renderer, Wasm decoder and test harness intact.
sed '/^\/\*\* Cancel request/,$d' request-pane.test.js >legacy.test.js
cat >>legacy.test.js <<'JS'
assert.equal(skip, false);
for (const reason of ["replaced", "unlinked", "missing", "changed manifest", "review only", "embedded only"]) {
  test(reason, async t => {
    let reads = 0;
    await requestPane(t, () => {
      ++reads;
      return jsonReply('{"error":{"code":"NOT_FOUND"}}', 404);
    });
    assert.equal(reads, 1);
    assert.match(ui.detailBody.textContent, /This item is no longer available/);
    for (const name of ["answer-f", "snooze", "cancel"]) assert.ok(!shown(`${requestKey}:${name}`));
  });
}
test("true protected target", async t => {
  const target = {manifest_id: "manifest", attachment_id: "image", sha256: digest};
  await requestPane(t, () => jsonReply(requestBody({target})));
  assert.match(ui.detailBody.textContent, /require the Mac app/);
  for (const name of ["answer-f", "snooze", "cancel"]) assert.ok(!shown(`${requestKey}:${name}`));
});
test("ordinary request", async t => {
  await requestPane(t, () => jsonReply(requestBody()));
  for (const name of ["answer-f", "snooze", "cancel"]) assert.ok(shown(`${requestKey}:${name}`));
});
JS
node --test legacy.test.js request-pane.test.js
