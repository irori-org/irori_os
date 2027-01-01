# Open Irori from the internet

This page explains how to open your Irori from outside your home, for example from a phone on mobile
data, through a [Cloudflare Tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/).
The **Cloudflare Tunnel** extension does the work on the Irori machine.

`cloudflared`, Cloudflare's own program, connects from your home to Cloudflare. You do not open a
port on your router. Visitors use an address on your own domain over https, with a certificate that
phones and browsers trust.

## What you need

- **An owner with a password in Irori.** The extension does not start without one, and stops if the
  last one is removed. Choose a long password: anyone on the internet can open the sign-in page.
- **A Cloudflare account and a domain** that uses Cloudflare for its DNS.
- **Irori 1.10.0 or later**, on Linux or macOS, on an x86_64 or arm64 machine.

Cloudflare decrypts the traffic at its servers and encrypts it again, so it can technically read what
you send through the tunnel, your password included. If you do not accept that, use a VPN to your
home instead.

## 1. Create the tunnel in Cloudflare

1. In the [Cloudflare dashboard](https://dash.cloudflare.com), open **Networking > Tunnels** and
   select **Create a tunnel**. Give it a name.
2. Select any operating system. Cloudflare shows an install command. **Copy it, but do not run it.**
   The long text at its end is the tunnel's token. Anyone who has the token can run your tunnel.

Create a new tunnel for Irori. If you use the token of a tunnel that already runs somewhere else,
Cloudflare divides the visitors between the two machines.

## 2. Install the extension

1. In Irori, open the **Extensions** page and install **Cloudflare Tunnel**.
2. Paste the command, or only the token, in **Tunnel token**, and save.

The first start downloads `cloudflared` from Cloudflare's releases on GitHub and compares it with a
checksum that is part of the extension. A file that does not match is deleted and never run. The
extension keeps the token with its other secrets: Irori's page never shows it again.

## 3. Connect an address to Irori

1. In Cloudflare, open the tunnel, then **Routes > Add route > Published application**.
2. Enter a subdomain and select your domain, for example `home.example.com`.
3. In **Service URL**, enter the address of Irori on its own machine: `http://127.0.0.1:8480`. Use
   your own port if you changed it.
4. If Irori runs with `--tls`, enter `https://127.0.0.1:8480`, and turn on **Disable TLS certificate
   verification** in the TLS settings under **Additional application settings**. This applies only
   between `cloudflared` and Irori, on the same machine.
5. Turn on **Always Use HTTPS** for the domain, in **SSL/TLS > Edge Certificates**. Irori also sends
   visitors from `http` to `https` itself.

Use `127.0.0.1` or `localhost`, not the machine's address on your network: Irori then knows that the
request comes from the tunnel, and counts wrong passwords for each visitor separately.

In a container, the extension runs in the same container as Irori, so `127.0.0.1` is correct there too.
Use the port inside the container.

## 4. Check it

If something is wrong, the extension's entry on the **Extensions** page says what to change.
The extension also finds a device, **Cloudflare Tunnel**. Add it from **+ Add device** to see
two entities:

| Entity | What it shows |
|---|---|
| Connected | Whether `cloudflared` is connected to Cloudflare |
| Public address | The addresses that lead to this Irori |

Then turn off Wi-Fi on your phone and open the address.

Once the device is added, the QR code in **Settings → Phone app**, which connects the Irori app for
Android, contains the public address too.

## What is different from outside

- **Without an owner password, Irori refuses every visitor** who comes through Cloudflare, whichever
  way `cloudflared` was started.
- **The terminal does not open from outside.** `[server] terminal = "any"` permits it
  ([config.md](specs/config.md) §3.5). We do not recommend it.
- **After 5 wrong passwords, a visitor waits 30 seconds**, whichever user names they tried. Other
  visitors, and people at home, do not wait. After 50 wrong passwords for one user name from any
  number of visitors, everyone outside waits 30 seconds to sign in with that name. A name that does
  not exist is treated the same, so the wait does not show which names exist. Whoever is already
  signed in stays signed in.
- **The sign-in cookie is sent over https only.**

For a second lock in front of Irori's own, put
[Cloudflare Access](https://developers.cloudflare.com/cloudflare-one/access-controls/) on the address.
Cloudflare then asks for its own sign-in first. If an extension receives a vendor's events (SwitchBot
can), let `/api/webhooks/` through without it: a vendor's cloud cannot sign in. For Tesla, let
`/.well-known/appspecific/` through too: Tesla reads Irori's public key there.

## Camera video

Camera video uses the same address. Read Cloudflare's
[service-specific terms](https://www.cloudflare.com/service-specific-terms-application-services/)
first: on the Free, Pro and Business plans they restrict video and other large files through its CDN,
and Cloudflare may limit a domain that serves them. The terms do not say whether that includes a
tunnel. If you watch cameras a lot from outside, a VPN to your home is safer.

## Turn it off

- Uninstall the extension, or
- add `cloudflared` to `[extensions] disabled` in `irori.toml`. Irori stops it within seconds, without
  a restart.

Both stop `cloudflared`, and the public address no longer leads to Irori. If the token may have
leaked, also delete or rotate it in Cloudflare.

## Another reverse proxy

If you already run `cloudflared` yourself, Irori still refuses its visitors while no owner has a
password, still marks the cookie, and still refuses the terminal. It cannot tell its visitors apart,
because it believes Cloudflare's headers only while this extension runs: wrong passwords from all of
them count together, so after 5 by anyone, for any name, everyone outside waits 30 seconds. Irori does not recognise other reverse proxies. If another one runs on the same
machine while this extension runs, make it remove the headers `cf-connecting-ip`, `cf-ray` and
`cf-visitor`: otherwise its visitors can write their own address, and only the limit of 50 wrong
passwords applies to them. See the note on `terminal` in
[config.md](specs/config.md) §3.5 before you use one.
