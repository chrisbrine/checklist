(() => {
  if (window !== top || location.href.split("#")[0] !== "__DOCUMENT__") return;
  const view = "__VIEW__";
  const run = async () => {
    const module = await import(new URL("./desktop-adapter.js", location.href).href);
    const {desktop, host} = await module.installDesktopAdapter({
      view, transportKind: "wry", readOnly: false, modifier: "__MODIFIER__", throwOnError: true,
    });
    const place = value => desktop.request("place", {place: value});
    await place("desktop-ready");
    __PROBE__
    __DRAFTS__
  };
  run().catch(() => {
    if (window.checklistDesktop) void window.checklistDesktop.request("failed").catch(() => {});
  });
})();
