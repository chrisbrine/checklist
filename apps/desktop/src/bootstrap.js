(() => {
  if (window !== top || location.href.split("#")[0] !== "__DOCUMENT__") return;
  const view = "__VIEW__";
  let smokeStage = "adapter";
  const run = async () => {
    const module = await import(new URL("./desktop-adapter.js", location.href).href);
    const {desktop, host} = await module.installDesktopAdapter({
      view, transportKind: "wry", readOnly: false, modifier: "__MODIFIER__", throwOnError: true,
    });
    const place = value => desktop.request("place", {place: value});
    { __DRAFTS__ }
    await place("desktop-ready");
    smokeStage = "workspace";
    __PROBE__
  };
  run().catch(error => {
    if (__SMOKE__) {
      // Never forward exception text, response data or stack traces over IPC.
      const kind = error?.name === "TimeoutError" ? "smoke-timeout:" : "smoke-error:";
      window.ipc.postMessage(kind + smokeStage);
      return;
    }
    if (window.checklistDesktop) void window.checklistDesktop.request("failed").catch(() => {});
  });
})();
