# The return page

Some services, such as Tesla, send a person to a public `https` page after they sign in. Most homes
have no public address. This page, at `https://my.irori-os.com`, sends the person back to their own
Irori, which completes the sign-in.

1. Irori adds its own address to the `state` of the sign-in link ([protocols.md](../docs/specs/protocols.md) §5).
2. The service opens `https://my.irori-os.com/irori/tesla` with that `state` and a sign-in code.
3. The page shows the address of the Irori. The person can change it, then presses **Continue**.

The page is static files. It stores nothing, sends nothing, and loads nothing from other sites. The
sign-in code is in the address, so the host of the page receives it. The code is of no use without
the client secret, which stays in the home. A person can use a page of their own instead: the
**Redirect address** in the settings of the extension.

## Test it

```sh
node --test return-page/home.test.mjs
```

## Publish it

Cloudflare hosts it. Requests for static files are free. `wrangler.jsonc` has the settings:

```sh
cd return-page && npx wrangler deploy
```
