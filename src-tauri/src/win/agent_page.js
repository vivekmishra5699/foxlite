// Agent tabs only, every document and frame, before the page's own scripts:
// what an agent's page doesn't get (`agent.rs`). It works in the background
// of someone else's desktop, so nothing here may put a window on their
// screen or touch their clipboard. Most of it Chromium only has to ask about
// once there is a click, and an agent can click.
(() => {
  const { apply, defineProperty, deleteProperty, getOwnPropertyDescriptor } = Reflect;
  const Str = String;
  const no = (what) => new DOMException(`${what} is not available in this tab.`, "NotAllowedError");
  // (A Proxy still looks like the browser's own function.)
  const instead = (owner, name, answer) => {
    const had = owner && getOwnPropertyDescriptor(owner, name);
    if (!had) return;
    const wrap = (f) => new Proxy(f, { apply: answer });
    if (typeof had.value === "function") had.value = wrap(had.value);
    else if (had.get) had.get = wrap(had.get);
    defineProperty(owner, name, had);
  };
  const refuse = (owner, ...names) => {
    for (const name of names) instead(owner, name, () => Promise.reject(no(name)));
  };
  const nothing = (owner, ...names) => {
    for (const name of names) instead(owner, name, () => undefined);
  };
  const type = (name) => globalThis[name] && globalThis[name].prototype;

  // The owner's clipboard.
  instead(Document.prototype, "execCommand", (real, doc, args) => {
    const command = Str(args[0]);
    if (/^(copy|cut|paste)$/i.test(command)) return false;
    return apply(real, doc, [command, args[1], args[2]]);
  });
  // Pickers of files and devices; other apps; keeping the screen on.
  for (const name of ["showOpenFilePicker", "showSaveFilePicker", "showDirectoryPicker", "EyeDropper"]) {
    deleteProperty(globalThis, name);
  }
  for (const name of ["clipboard", "usb", "hid", "serial", "bluetooth", "share", "canShare", "wakeLock"]) {
    deleteProperty(Navigator.prototype, name);
  }
  // Windows Hello, passkeys, wallets.
  refuse(type("CredentialsContainer"), "get", "create");
  refuse(type("PaymentRequest"), "show");
  // The whole screen, windows over others, what is on the screen.
  refuse(type("Element"), "requestFullscreen");
  nothing(type("Element"), "webkitRequestFullscreen", "webkitRequestFullScreen");
  nothing(type("HTMLVideoElement"), "webkitEnterFullscreen", "webkitEnterFullScreen");
  for (const name of ["fullscreenEnabled", "webkitFullscreenEnabled", "pictureInPictureEnabled"]) {
    instead(Document.prototype, name, () => false);
  }
  refuse(type("HTMLVideoElement"), "requestPictureInPicture");
  refuse(type("DocumentPictureInPicture"), "requestWindow");
  refuse(type("MediaDevices"), "getDisplayMedia");
  // Lists and calendars that would open on the desktop; printing.
  nothing(type("HTMLInputElement"), "showPicker");
  nothing(type("HTMLSelectElement"), "showPicker");
  nothing(globalThis, "print");
})();
