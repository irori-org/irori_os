# irori-protocol-ical

Calendars read from iCalendar (ICS) links. Each calendar is one `calendar` entity: on while an
event is on, with that event and the next one. Read-only.

## Setting it up

1. Set the home's time zone in Settings, if it isn't set. Without it no calendar is shown.
2. In this extension's settings, enter a name for each calendar, for example `Family`.
3. On the Devices page, each named calendar shows a field for its link. Paste the link there.
4. A device named "Calendars" is then found. Add it to the home: its entities appear after that.

Where the link is:

| Calendar | Link |
|---|---|
| Google Calendar | On a computer: Settings, the calendar's name, Integrate calendar, "Secret address in iCal format". A Google Workspace administrator can turn this off |
| iCloud | Share the calendar as a public calendar, and copy its link (`webcal://…`) |
| Outlook | Settings, Shared calendars, Publish a calendar, and copy the ICS link |
| Nextcloud | The calendar's share link, "Copy subscription link" |

**Whoever has the link can read the whole calendar.** Irori stores it in `secrets.toml`, sends it
only to the server it names, and never shows, logs or returns it. A link that starts with
`http://` is accepted, for a server on the local network, and is sent unencrypted. A server can
redirect the request, but not from `https://` to `http://`. To withdraw a Google link, use
"Reset" beside it. When the old link stops working, the Devices page shows the field for the new
one; it does the same for a link that never worked. Links entered in the extension's settings
instead are changed only there, all of them together.

**Removing a calendar's name from the settings doesn't delete its link.** The link stays in
`secrets.toml`, and in every backup of the home, and is used again if the name returns. To
delete it, remove its line under `[ical.links]` in `secrets.toml`. To make the link itself
useless, withdraw it where the calendar is kept.

## What it does

- **Reads each calendar** every 15 minutes, or every `refresh_minutes` (5 to 1440). It asks only
  for changes where the server supports that (`ETag`, `Last-Modified`). Google can take hours to
  put a change into the link's file; Irori can't make that faster.
- **Follows the clock between reads**: an event begins and ends on time.
- **Works out repeating events** (`RRULE`, `RDATE`, `EXDATE`), with moved and cancelled instances.
  A weekly event stays at its time of day in its own time zone when the clocks change.
- **Knows time zones** by their usual names, by Windows' names, as Outlook writes them, and by the
  offsets in the calendar file itself.
- **Uses the home's time zone** for all-day events, for times without a zone, and for a zone it
  can't work out. The extension's status says how many events are in such a zone.
- **Keeps the last copy** when a calendar can't be read. After 24 hours without an answer the
  entity becomes unavailable. The copy is in memory only: after a restart of Irori or of the
  extension, or a change to its settings, a calendar is unavailable until it is read again. One
  calendar failing doesn't affect the others.

When several events are on, the entity shows the one that started last, and the shorter of two
that started together.

## In an automation

The entity's value is whether an event is on. Its fields are `event`, `start`, `end`, `location`,
`next_event` and `next_start`; a moment reads as `2026-11-20 09:00`, or `2026-11-20` for an all-day
event. `next_event` is the first event that hasn't begun, whether or not one is on now.

A trigger on the entity turning on fires when an event begins and no other is on. It doesn't fire
for an event that begins as another ends, or during an all-day event: the value stays on. To catch
those too, add a trigger on the field `start` with no value, and a condition that the entity is on.
That also fires when a short event ends during a longer one, because `start` changes back.

## Limits

- Events that repeat every hour, minute or second are left out, and so is an event Irori can't
  read. The extension's status says how many.
- An event with more than 10 repeat rules, or with a rule that gives more than 24 times a day, is
  left out in the same way.
- A calendar file can be at most 20 MB.
- Working out a calendar can take at most 10 seconds. One that takes longer is unavailable, the
  status says so, and Irori tries again after an hour or when the file changes. The other
  calendars are not affected.
- An event marked "free" counts like any other.
- Tested against made-up calendars on a local stand-in server, not yet a real account.

Left out: signing in to Google, CalDAV, and adding or changing events.

## Tests

`cargo test -p irori-protocol-ical` runs everything against a stand-in server on this machine.
