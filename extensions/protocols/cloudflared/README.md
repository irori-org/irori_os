# irori-protocol-cloudflared

Opens Irori from the internet through a Cloudflare Tunnel, with the person's own Cloudflare account
and domain. How to set it up is in [docs/remote-access.md](../../../docs/remote-access.md).

Cloudflare's own [`cloudflared`](https://github.com/cloudflare/cloudflared) (Apache-2.0) does the
work. This extension:

- **Downloads it once**: one release, named in `src/install.rs` with the SHA-256 of each build. A
  file that doesn't match is deleted before anything in it is unpacked or run. It is kept in the
  extension's own package directory, so it isn't part of a backup. A copy that was damaged, by a
  power cut for example, is noticed at the next start and downloaded again. `cloudflared` doesn't update
  itself: a newer one comes with a new version of this extension.
- **Runs it while the extension runs.** The token goes in its environment, never on the command
  line or in the log. It gets its own settings file, so it doesn't read one that belongs to
  another tunnel on the machine.
- **Says how it's doing.** It asks `cloudflared`, on a port only this machine can reach, whether it
  is connected and which addresses the tunnel serves. An address counts as Irori's only when its
  service URL is this Irori, on this machine. When none is, the extension says what to change.

Its manifest declares `expose`, so the core runs it only while an owner of the home has a password
(`docs/specs/extensions.md` §7).

## Settings

| Setting | |
|---|---|
| `token` | The tunnel's token, or the whole install command that Cloudflare shows. Required |

## Raising `cloudflared`

1. Change `VERSION` and the four checksums in `src/install.rs`. Use the SHA-256 digest that GitHub
   shows beside each file of the release, or run `sha256sum` on the downloaded file. Don't use the
   checksums in the text of the release notes: for the two macOS files they are of the program
   inside the archive, not of the `.tgz` that is downloaded and checked.
2. Raise the version in `irori-extension.toml` and `extensions/official.toml`.
3. Check that `/ready` and `/config` still answer as `src/tunnel.rs` reads them.

## Tests

The tests run a shell script in place of `cloudflared` and answer for it. They never reach
Cloudflare, and never download or run the real program.
