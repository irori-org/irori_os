// Which Irori a sign-in belongs to. Irori's own page adds its address to the `state` of the
// sign-in link, as `<random>.<address in hex>`, and the service sends `state` back unchanged.

/** The address of the person's Irori (scheme, host and port), or null. */
export function homeOf(state) {
  const hex = /^[^.]+\.((?:[0-9a-f]{2}){8,256})$/.exec(state ?? "")?.[1];
  if (!hex) return null;
  const text = String.fromCharCode(...hex.match(/../g).map((byte) => parseInt(byte, 16)));
  try {
    const url = new URL(text);
    const web = url.protocol === "http:" || url.protocol === "https:";
    // Only an address and nothing more: no path, no user name, nothing the browser reads anew.
    return web && url.origin === text ? text : null;
  } catch {
    return null;
  }
}

/** Where to send the person: the landing page of their own Irori, with what the service said. */
export function target(path, search) {
  const extension = /^\/irori\/([a-z0-9_]+)\/?$/.exec(path)?.[1];
  const home = homeOf(new URLSearchParams(search).get("state"));
  return extension && home ? { home, url: `${home}/irori/${extension}${search}` } : null;
}
