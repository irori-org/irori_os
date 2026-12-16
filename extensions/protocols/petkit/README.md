# irori-protocol-petkit

PetKit feeders and litter boxes through PetKit's cloud: the Fresh Element Mini (and Mini Pro)
feeder, and the Pura X, Pura Max, Pura Max 2 and Purobot litter boxes. Feeders show their food,
desiccant and what they've dispensed today, and can be fed from a page or an automation. Litter
boxes show their litter, waste bin, deodorant and what they're doing, and can be told to clean,
dump, deodorize or level, or to pause, resume or stop.

PetKit publishes no API. This talks to PetKit's cloud the way the PetKit app does, as the
community worked it out for Home Assistant: [`pypetkitapi`](https://github.com/Jezza34000/py-petkit-api)
by Jezza34000 (MIT), which Home Assistant's PetKit integration runs on. No code is taken from it;
the calls, fields and codes are. PetKit can change any of it without notice.

## What it does

- **Signs in** with the account's email and password: the passport server names the account's
  regional server, which hands out a session. The password leaves the machine only as its MD5
  hash, as the app sends it, and only over HTTPS to one of PetKit's hosts listed in the manifest,
  whatever the passport server says. Redirects are never followed.
- **Lists the account's devices** at start and every 6 hours: its own, and those shared to it
  from another account. A device removed in the PetKit app is removed at the next listing. An
  answer Irori can't read is not taken as an empty account: the devices stay.
  Kinds it doesn't read yet (other feeders, fountains, purifiers) are listed as found but
  unusable.
- **Reads each device** with one call, one at a time, every new one right after the listing.
  After that, reads are spread over the day so Irori's share of calls lasts until midnight UTC,
  and a device is never read more than once a minute. 10% of the share is kept back for feeds.
- **Keeps the readings** between runs: at start they're reported as replayed straight away.
- **Marks a device unavailable** when PetKit says it's offline, or after PetKit refuses three
  reads of it in a row, so a reading that stopped updating doesn't look current.

### Feeders (Fresh Element Mini)

| Entity | What |
|---|---|
| Feed amount | A slider of 5 g to 50 g, in fives: what Serve dispenses. Irori keeps it; nothing is sent until Serve. 10 g to begin with |
| Serve | A button: dispenses the feed amount now, once |
| Food low | On when the hopper's sensor sees too little food |
| Fed today | Grams dispensed today, planned meals and extra feeds together |
| Planned today | Grams today's meal plan dispenses |
| Desiccant left | Days until the desiccant needs changing |
| Error, Wi-Fi signal | Diagnostics |

An automation feeds in two steps: `number.set_value` on Feed amount, then `button.press` on
Serve. Any amount the feeder doesn't dispense (0, 55, 12…) is refused before it reaches PetKit,
so a typo can't empty the hopper. The day of the feed is counted in the home's time zone, as
PetKit counts it.

**A feed, or a litter box command, is never sent twice on its own.** When PetKit doesn't answer,
or answers that it's busy, the call fails and says the device may have carried it out: sending
it again could feed twice. The one exception is PetKit refusing the session, which it does before acting: Irori
signs in and sends it once more.

### Litter boxes (Pura X, Pura Max, Pura Max 2, Purobot)

| Entity | What |
|---|---|
| Status | idle, cleaning, dumping, deodorizing, resetting, levelling, calibrating, maintenance, paused, or busy |
| Litter level, Litter weight | In %, and in kg |
| Litter low, Waste bin full | Problems to act on |
| Uses today | Visits counted today |
| Deodorant level (Pura X), Odour eliminator left (Pura Max), Purifier left (Purobot) | In % or days |
| Error, Wi-Fi signal | Diagnostics |
| Clean | Starts a cleaning cycle |
| Dump litter (Pura X, Pura Max) | Empties all the litter into the waste bin |
| Deodorize (Pura X) | Sprays its deodorant |
| Level litter | Levels the litter |
| Pause, Resume, Stop | Pause, resume or end what the box is doing. Refused while it's idle |

The buttons send what the PetKit app sends (`controlDevice`); the box's own safety checks still
apply. Deodorize isn't offered on the Pura Max: it
needs the separate odour eliminator spray, which the extension can't see.

## Settings

```toml
[petkit]
email = "…"
# A secret: kept in secrets.toml and never shown again.
password = "…"
# The country or region the account was made in, as the PetKit app lists it.
region = "JP"
# The home's time zone: PetKit counts a feeder's day in it.
time_zone = "Asia/Tokyo"
# Irori's calls a day (200–20 000). Default 3 000.
daily_calls = 3000
```

Give the email, password, region and time zone together, or none of them.

## Sharing the account

**Signing in may sign out another app on the same account.** PetKit seems to keep one session
per account and client: Home Assistant's PetKit integration and the PetKit app may lose theirs
when Irori signs in, and sign Irori out in turn when they sign in again. So:

- The session is kept in the extension's store, so restarting the extension or Irori doesn't
  sign in again while it lasts. Unlike the password, which is in `secrets.toml`, the session id
  is in the store; it is enough to read and feed until it expires. Both are in Irori's
  encrypted backup.
- Irori tries to sign in at most once every 15 minutes, and at most 6 times a day (UTC). Failed
  attempts count too, and the gap holds across restarts. An attempt that found no connection
  at all reached nobody, so it doesn't count against the 6; the 15-minute gap still applies.
- A refused password, or any other refusal of the sign-in itself (a locked account, say), is
  never tried again until the settings are saved, so the account isn't locked.
- When PetKit ends Irori's session within an hour of signing in, the extension's health says
  another app is probably signed in to the same account.

The way round it is a second PetKit account, with the feeders and litter boxes shared to it from
the PetKit app; give Irori that one. Shared devices are found the same way.

PetKit publishes no call limit. Home Assistant's integration reads every device once a minute, with
several calls each, without trouble; `daily_calls` keeps Irori well below that. When PetKit asks
to slow down (HTTP 429) or says it's busy (HTTP 502–504, or its own busy code), reading pauses for
at least 30 seconds, or as long as PetKit asks, and longer while it continues. Feeds are not held
back.

## Not yet

- Litter box settings, such as auto-cleaning, and maintenance mode.
- Other feeders (Solo, Gemini, YumShare), fountains and purifiers.
- PetKit's records: which cat used the box, how much each ate.
- Tried on real devices and a real account: everything here was built against a stand-in for
  PetKit's cloud, from what the community learned.
