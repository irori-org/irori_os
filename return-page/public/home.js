// Which Irori a sign-in belongs to. Irori's own page adds its address to the `state` of the
// sign-in link, as `<random>.<address in hex>`, and the service sends `state` back unchanged.

/** The address of the person's Irori (scheme, host and port), or null. */
export function homeOf(state) {
  const hex = /^[^.]+\.((?:[0-9a-f]{2}){8,256})$/.exec(state ?? "")?.[1];
  if (!hex) return null;
  const text = String.fromCharCode(...hex.match(/../g).map((byte) => parseInt(byte, 16)));
  // Only an address and nothing more: no path, no user name, nothing the browser reads anew.
  return webOrigin(text) === text ? text : null;
}

/** What a person typed as the address of their Irori, or null. Without `http`, it is `http://`. */
export function typedHome(text) {
  const typed = text.trim();
  if (!typed || /\s/.test(typed)) return null;
  return webOrigin(/^[a-z][a-z0-9+.-]*:\/\//i.test(typed) ? typed : `http://${typed}`);
}

function webOrigin(text) {
  try {
    const url = new URL(text);
    const web = url.protocol === "http:" || url.protocol === "https:";
    return web && !url.username && !url.password ? url.origin : null;
  } catch {
    return null;
  }
}

/** The extension that waits for the sign-in, from this page's path, or null. */
export function extensionOf(path) {
  return /^\/irori\/([a-z0-9_]+)\/?$/.exec(path)?.[1] ?? null;
}

/** The landing page of that Irori, with what the service said. */
export function landing(home, extension, search) {
  return `${home}/irori/${extension}${search}`;
}
