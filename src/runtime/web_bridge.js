// Ported from Nightcap (src/webview/webview_helper_policy.cc). Roblox's pages
// look for the object their Android app provides.
(() => {
  "use strict";
  const handlers = window.webkit && window.webkit.messageHandlers;
  const handler = handlers && handlers.executeRoblox;
  if (!handler) {
    return;
  }
  const fixed = (value) => ({
    value, enumerable: true, writable: false, configurable: false
  });
  const bridge = {};
  Object.defineProperty(bridge, "executeRoblox",
    fixed((query) => handler.postMessage(JSON.parse(query))));
  try {
    Object.defineProperty(window, "__globalRobloxAndroidBridge__", fixed(bridge));
  } catch (_) {
    // The page already defined it and must not lose its own object.
  }
})();
