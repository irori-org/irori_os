# Spec: the command line

Status: **shipped** (ROADMAP C22).

`irori` is one binary. `irori serve` (also `irori run`) is the server. Every other command
talks to a server that is already running, over the public API (`docs/specs/api.md`), or
removes what `install.sh` put on this machine.

The page is still where you draw a floor plan, pick a city on the map, turn motion on and
off, and edit a flow on the canvas. The CLI reads and changes the same home those pages do.

## Which server

A remote command finds Irori in this order:

1. `--url`, or `IRORI_URL`.
2. `<data>/cli.url` when `--data` is set. If that file is missing, the command stops. It
   does not guess port 8480, which might be a different Irori.
3. `./data/cli.url`, when that file is there.
4. `http://127.0.0.1:8480`.

`serve` writes `<data>/cli.url` after it binds. A bind of `0.0.0.0` or `::` is written as
`127.0.0.1` or `::1`, so a CLI on the same machine can connect. `--url` wins over the file.
The file is removed when the server stops, and when a start fails after the bind. A
restart leaves it, and the new process replaces it.

`--data` on a remote command is that directory. Put it before the subcommand.
`entities call` uses `--data` for the action's JSON.

```sh
irori status --url http://127.0.0.1:8480
irori devices --data /var/lib/irori list
```

## Who is calling

| | |
|---|---|
| `--token`, `IRORI_TOKEN` | A program token. Reads and service calls its scopes allow. Setup changes are refused, and the CLI adds: sign in with `irori login`. |
| `--setup-code`, `IRORI_SETUP_CODE` | The setup code of a home with no owner yet (`api.md` §1.1), sent with every request. Without `--url` it is read from `setup.code` next to `cli.url`, so it is only needed for a server elsewhere. A file's code is never sent to a `--url`. |
| `irori login` | The page's session. The password is asked (or read with `--password-stdin`) and is not saved. The cookie goes in `$XDG_CONFIG_HOME/irori/session`, or `~/.config/irori/session`, mode `0600`. It is used only when its origin matches this server. |

A session is the owner (or whoever signed in) for the API's rules. The CLI sends
`x-irori-ui: 1` on changes made with that cookie, because it is Irori's own program, the
same way the page does. A bearer token never sends that header. Tokens do not gain the
ability to install extensions, mint tokens, or restart.

`irori logout` deletes the session file and asks the server it came from to forget the
session, with this command's `--insecure` and `--ca`. If that server can't be told, it
says so: the session is gone from this machine and still open on Irori.

`irori login` says which server it is signing in to before it asks for the password.
With `IRORI_TOKEN` set, the token is used ahead of a saved session.

On an open home, with no owner yet, commands that only need to reach the server work
without a login. `restart` still sends `x-irori-ui`, which that route always requires.

## Flags on every remote command

`--url`, `--token`, `--setup-code`, `--insecure`, `--ca`, `--json`, `--yes` can sit on the command or on
a subcommand, after the command's name: `irori status --url …`, not `irori --url … status`. `--data` sits on the command, before the subcommand.

`--insecure` skips certificate checks, for the certificate Irori made itself.
`--ca <pem>` trusts that file as well as the system roots.

`--json` prints one pretty JSON document on stdout. A failure prints
`{ "error": "…" }` and exits 1. Clap's own refusal of a bad invocation stays exit 2.

A destructive command asks on a terminal. Without a terminal, or with `--json`, it
refuses unless `--yes` is set. `--yes` does not skip the full-access sentence.

## Commands

`irori help <command>` lists the rest.

| Command | What it does |
|---|---|
| `serve` / `run` | The server. |
| `version` | The build. `--json` for a machine. |
| `completions <shell>` | A completion script for the named shell. |
| `uninstall` | What `install.sh` put down. See below. |
| `login` / `logout` / `status` | Sign in, sign out, and whether this Irori is up. |
| `devices` | List, show, add, rename, move to a room, describe, remove. |
| `entities` | List, show, rename, history, summary, call. |
| `areas` / `floors` | Rooms and levels. |
| `floorplan` | `get` prints the plan as JSON. `put <file>` replaces it. Drawing stays on the page. |
| `watch` | State changes until Ctrl-C. |
| `extensions` | Catalog (the official extensions, the list of extensions from other authors, and what is installed from an address), install (one from another author is shown and asked about first, or needs `--yes` in a script), install from a URL, uninstall, settings, secrets, actions, log. `history <id>` lists the sensors whose long-term statistics the extension can bring over; `--import <entity>,…` or `--import-energy` keeps them (`docs/specs/protocols.md` §5.7). |
| `helpers` | The values Irori keeps itself. `list`; `add <kind> <name>` with that kind's settings (`--min`, `--max`, `--step`, `--unit`, `--option`, `--initial`…); `set <kind> <id>` to change them; `remove <kind> <id>`. Kinds: `toggle`, `number`, `counter`, `choice`, `text`, `button`, `date`, `time`, `datetime`, `timer` (its length is `--step`, in seconds), `schedule`, `list`, `group`, `threshold`, `trend`, `meter`, `integral`, `derivative`, `statistics`, `history`, `mould-risk`, `room-thermostat`. Any setting can be given as `--set key=value`, a value reading as JSON where it does: `irori helpers add threshold "Too warm" --set source=sensor.lounge --set above=26`. `helpers toggle add|remove` still works. |
| `token` | List, create, revoke. The secret is printed once. |
| `users` | List, add, edit, remove. A person may be given only some rooms: `add Leo --areas hall,study`; `edit leo --areas hall`, `--no-rooms` (can sign in and sees nothing), `--whole-home` (all of it again). `list` says which rooms each person has. See `docs/specs/access.md`. |
| `place` | Show, or set coordinates, an optional label, and a time zone. No map search. |
| `recorder` | How long history is kept. |
| `audit` | Who did what, for an owner. `list` is the newest rows first: `--user <id>` (a person, and the programs made for them), `--kind <name>` (`command`, `sign_in`, `person_changed`…), `--outcome ok\|denied\|failed`, `--since <time>` (an RFC 3339 time, or a span back from now: `12h`, `7d`), `--limit <n>` (50). `--json` gives the page the API does. A token cannot read it. |
| `backup` | `create`, `list`, `verify`, `restore`, `key`. Works on the files of a home (`--config`, `--data`), not the API, so it runs with no server; `restore` needs it stopped (`--keep-history`, or `--only settings,extensions,state,history,activity`; without `--only` the activity log stays as it is). A encrypted backup asks for its key (`--key`, `IRORI_BACKUP_KEY`). See `docs/specs/backup.md`. |
| `logs` | What this Irori has said since it started. |
| `restart` | Start this Irori again. It stays where it runs. |
| `update` | Look for a new version of Irori, ask, install it, and wait until it is back. `--check` only looks. See below. |
| `automations` | Flows. Also `rules`. The extension has to be installed. |
| `dashboards` | `list`, `push <dir> [--id]`, `pull <id> <dir>`, `versions <id>`, `restore <id> <version>`, `remove <id>`, `guide` ([dashboards.md](dashboards.md) §8). Pushing needs an owner's sign-in (`irori login`) |
| `assistant` | Only in a build with the assistant. |

`entities call <id> <command>` posts `/api/command`. `on`, `off`, and `toggle` call
`turn_on`, `turn_off`, and `toggle`. `--data` is a JSON object, the action's data.

`entities history <id>` is the last day. `--since <timestamp>` keeps later rows of that
day. Older readings are `entities summary <id> --since <timestamp>`.

`devices remove` unpairs a Zigbee device first. If the network doesn't answer, the error
names `unpair_failed` and the device stays. `--force` removes it anyway. It still asks:
only `--yes` skips the question.

An id is one segment of the API's path, whatever is in it. `..` is not an id.

`extensions install` prints the full-access sentence when the package has it, in the same
words as the page: full access to this machine, and that it can download and run other
programs, the same as a terminal. The install is sent only after a yes, or when
`--approve-full-access` was passed. `--yes` alone does not approve it. `install-url`
downloads the package and prints what its manifest says before anything is installed: name,
version, author, licence, source ("not given" for one its author left out), whether its id is an official extension's, everything in its `[permissions]`, a line each, and whether that amounts to
full access or makes Irori reachable from the internet (`expose`). It also says when the extension can receive messages without a sign-in (`webhook`). On a terminal it then asks; `--yes` skips the question for a package that has neither
of those two. A package that has either needs a yes on the terminal or `--approve-full-access`.
A pipe and `--json` install a package that has neither without asking, and refuse one that has.
`extensions uninstall` with no id is a numbered menu on a terminal. There is no `--all`.
When an extension keeps something for the next install, for example a private key, the question says
what. `--forget` deletes that too.
`--json` with no id refuses, and asks for an id.

`automations validate` reads a flow JSON file, or the saved flow when you pass its id and
no file. Errors exit 1. Saving a flow and the canvas stay on the page.
`automations test --dry` does not touch the home.

`watch` opens `/api/ws`. `--insecure` with an `https` URL is refused: use `http` on this
machine, or trust the certificate with `--ca`, which the socket honours as every other
command does. With `--json`, each frame is its own document, and so is each line of
`extensions log --follow` and each event of `assistant install` and `assistant pull`.

`place set` takes `--latitude`, `--longitude`, `--timezone`, and an optional `--label`.
The label is the place's name, not a name for the home.

## `irori update`

The server does the work, the same as the install button on its page: it makes a backup, checks
the download, replaces its own binary and restarts. So `--url` updates an Irori elsewhere.

The command asks the server to look for a release, and shows the version and where its notes are.
On a terminal it then asks; a pipe and `--json` need `--yes`. It ends when the new version
answers, or with the reason that the install failed. An Irori that cannot replace itself (a
container image, a build from source) says that a new version exists, and exits 1.

A version that was skipped is not installed. Extensions update separately: the command names those
with an update, and `irori extensions install <id> --update` installs one.

`--json` prints `version` (the one that runs now), `latest_version`, `available`, `updated`, and
`extensions` (the ids with an update).

## `irori uninstall`

This does not call the API. On a terminal it is a menu. Without one, pass `--binary`,
`--unit`, or `--purge <dir>`.

- `--binary` removes the binary only when it is the one `install.sh` put in
  `~/.irori/bin/irori` or `/usr/local/bin/irori`, or under an `IRORI_HOME` of your own
  whose `# irori` PATH line is still in the shell config. This install's PATH line is
  taken out first, then the binary. Another install's line stays. A development binary is left where it is.
- `--unit` disables and deletes `/etc/systemd/system/irori.service`. When there is no
  unit it says so and carries on.
- `--purge <dir>` deletes that directory. It is refused for `/`, for your home directory
  and anything it sits inside, for `/usr/local` and `/opt`, and for a directory with
  nothing of Irori's in it: it has to hold `irori.toml`, `irori.db`, `cli.url` or
  `packages`, or be an install with only `bin/irori` in it.

Everything that can be refused is refused before anything is removed.

`--yes` skips the question. It does not choose what to remove.
