# irori-protocol-switchbot

SwitchBot devices through SwitchBot's cloud API (v1.1) and over Bluetooth: meters and hubs,
contact, motion, presence and leak sensors, locks, the Bot, plugs and relays, curtains, roller
shades, blind tilts, the garage door opener, humidifiers, robot vacuums, and the infrared remotes
of its hubs. With an account,
readings and commands go through SwitchBot's servers, which is also how devices behind a hub are
reached. The account's token stays on this machine. Devices near this machine are also read
from what they broadcast over Bluetooth, which needs no account and spends none of its calls.
Locks, Bots and curtains near this machine are also commanded over Bluetooth.

## Signing in

Open the extension's settings, or "+ Add device" and SwitchBot, and sign in. That is the whole setup:
Irori gets the account's API token, its devices and the Bluetooth key of each lock.

- **With the SwitchBot app**: Irori shows a QR code. Scan it with the app and confirm. This works for
  every account, also with Apple, Google or two-step verification.
- **With a password**: enter the account's email address and password. Irori sends them to SwitchBot
  once, over https, and does not save them. Use this when Irori is open on the same phone as the app.
- **What is kept**: the API token, its secret key and the lock keys, in Irori's database on this
  machine, which only Irori's own user can read. They are never sent to a page or written to the log.
  Backups contain them.
- **Signing out** deletes all of it, and Irori's address for events from the account.
- **Other apps are not affected.** Irori reads the account's existing token and never makes a new one,
  so Home Assistant keeps working.
- **SwitchBot does not document this sign-in.** It is the one its own command-line tool
  ([switchbot-openapi-cli](https://github.com/OpenWonderLabs/switchbot-openapi-cli)) uses, and for
  lock keys, [pySwitchbot](https://github.com/sblibs/pySwitchbot) (both MIT). If SwitchBot changes it,
  the manual setup below still works.

## What it does

- **Lists the account's devices** at start and every 6 hours. A device is keyed by its
  `deviceId`, which is its MAC address (upper case, no colons), the same id it has over
  Bluetooth. A device reached through a hub says so (`via_device`), and the hub is described
  first. A device deleted in the SwitchBot app is removed at the next listing.
- **Lists what it can't use yet** as found but unusable: device types without a mapping (bulbs,
  fans, cameras…), and infrared remotes whose buttons it doesn't know.
- **Reads each device's status**, one call at a time. Every new device is read once right after
  the listing. After that, calls are spread over the day so Irori's share lasts until midnight
  UTC, when SwitchBot's count starts again. Leak and contact sensors, locks and the garage door
  opener are read twice as often as the rest. A hub with no sensors of its own is never read.
- **Merges what SwitchBot says** into one reading per device, so a field missing from one answer
  keeps its last value. The device list and readings are kept between runs: at start they're
  described and reported as replayed straight away, even on a day SwitchBot refuses every call.
- **Carries out commands** and answers once SwitchBot has taken them. It shows no state it hasn't
  read: the device is read again 6 seconds later, and that reading is reported on behalf of the
  call. SwitchBot's "something went wrong" (190) is tried once more.
- **Marks a device unavailable** when SwitchBot says it (161) or its hub (171) is offline. A hub
  offline is marked unavailable too, and the extension's health names it.

## Bluetooth

SwitchBot devices broadcast their readings a few times a second, unencrypted, locks included.
The extension listens and reads them: a device is one Irori device whichever way it's reached,
because its Bluetooth broadcast carries the same MAC address the cloud uses as its id.

- **A device heard in the last 10 minutes isn't read through the cloud**, so the account's calls
  go to what's out of range.
- **With an account**, only the account's devices are taken; a neighbour's meter heard through
  the wall is ignored. A device removed from the account but still heard stays, over Bluetooth.
- **Without an account**, SwitchBot devices heard are found and named after their type and the
  end of their address ("Contact Sensor 5E1F"), up to 256 at a time. One that falls quiet for 10
  minutes is unavailable. After a day unheard the extension forgets it, so a neighbour's device
  passing through doesn't stay; one you added stays in the home, unavailable until it's heard
  again.
- **With 256 kept**, a new device heard is left out, and the log says so once each time the list
  fills. None is dropped to make room, so made-up addresses can't push yours out; room comes back
  as quiet devices are forgotten after a day. A device the extension forgot (the last 256 of
  them) is let back in when heard again even with the list full, so one you added comes back.
- **A contact sensor heard nearby is never read through the cloud.** Locks, the garage door opener
  and leak sensors are still read every 10 minutes, to check their broadcasts.
- **Locks, Bots and curtains are commanded over Bluetooth** when this machine's own adapter heard
  them in the last minute (see below). Everything else is commanded through the cloud, and only
  read without an account.
- **No adapter, or Bluetooth off**: with an account, the extension carries on through the cloud
  and logs why; without one, its health says Bluetooth isn't working and why. It tries again
  every minute.

**Adverts aren't signed.** Anyone nearby with a Bluetooth radio could broadcast an advert that
looks like one of your devices: a lock saying it's locked, a leak sensor saying it's dry. That
also keeps the cloud from being asked about that device for 10 minutes. Home Assistant's
SwitchBot Bluetooth integration reads them the same way. For a contact sensor nobody checks the
broadcast against the cloud, so do not let a contact sensor alone decide something that matters,
such as unlocking a door. A lock's commands are encrypted with its key. Turn `bluetooth` off to read only from the cloud.

**Through ESPHome Bluetooth proxies.** Devices out of this machine's range are heard through the
ESPHome boards around the house that are Bluetooth proxies, once they're named in the ESPHome
extension's settings (`bluetooth_proxies`, see its README). The extension asks ESPHome every two
seconds for the SwitchBot adverts its proxies heard, and reads them the same way. A device is
heard through whichever proxies reach it, and the network map links it to each with its signal.
It's on unless `bluetooth_proxies` is off; without ESPHome or a named proxy it asks once a minute
and carries on as before. It doesn't need this machine's own Bluetooth (`bluetooth`), so it also
works on a machine with no adapter, or a Mac where Irori has no Bluetooth permission.

It uses [btleplug](https://github.com/deviceplug/btleplug): CoreBluetooth on macOS, BlueZ over
D-Bus on Linux. On Linux it needs `bluetoothd` running and the system D-Bus reachable (in Docker,
mount `/run/dbus`); no extra capabilities. The Linux build links libdbus statically, which is
used under the Academic Free License 2.1. On macOS the first scan may ask for Bluetooth access
for the app running Irori.

## Commands over Bluetooth

A lock, a Bot or a curtain within range of this machine is commanded directly. This spends no calls
and works with the internet unplugged.

**A lock needs its key.** Irori gets it from your account when you [sign in](#signing-in). The key
opens your door, so it is never shown. Pairing the lock again in the SwitchBot app changes it: sign
out and in again for the new one. Until then, Irori uses the cloud for that lock. When a lock has no
key, for example because you added it to the account later, the extension says so and offers the
sign-in again. SwitchBot gives a lock's key only to the account that owns the lock.

- **Unlock never pulls the latch.** Irori sends the lock's "unlock without unlatching" command. Open
  (the latch too, on locks that have one) goes through the cloud when there is an account, and over
  Bluetooth otherwise.
- **While the bolt turns**, Irori keeps the connection and asks the lock where the bolt is, so the
  new state comes from the lock itself.
- **If the device cannot be reached or refuses the command**, Irori uses the cloud, when there is an
  account. **If the connection is lost after the command was sent**, the device may have carried it
  out: Irori does not send it again, and says so.
- **A Bot protected with a password** is commanded through the cloud. So is a lock whose Bluetooth
  messages disagree with the cloud, until they agree again.
- **Only this machine's own adapter** opens connections. ESPHome Bluetooth proxies are used to read
  devices, not yet to command them.

## Events from SwitchBot (webhook)

SwitchBot can tell Irori of a change as it happens. Irori must then be reachable from the internet
over https, for example through the [Cloudflare Tunnel extension](../../../docs/remote-access.md),
and an owner must have a password. Enter that address in `webhook_address`, and Irori registers
itself with SwitchBot. If Cloudflare Access protects the address, exclude `/api/webhooks/` from it:
SwitchBot cannot sign in.

- **An account sends its events to one address.** If another app receives them, such as Home
  Assistant, Irori does not replace it: the extension says so and reads the devices as before.
- **Contact sensors** are then read only every 6 hours, as long as at least one event of any device
  arrived in the last 24 hours. Other devices are still read as before.
- **SwitchBot does not sign its events.** The address Irori registers ends with a 64-character
  secret, and Irori answers anything else as if there were nothing there.
- **An event can arrive late.** When the device said how its lock, door or leak is over Bluetooth after
  the event happened, Irori believes the device. If the two disagree, it also asks the cloud.
- **Turned off or removed**, the extension deletes its own address from the account, and no other.
- **To replace the secret**, for example because the address was seen by someone else, empty
  `webhook_address` and save. After a minute, if the extension shows no warning that the address was
  not deleted, enter the address again. Irori makes a new secret.
- Asking SwitchBot about the webhook takes about 4 calls a day.

## Infrared remotes

Each remote a SwitchBot hub has learned is a device with buttons, sent through the cloud by the hub.
Infrared gives no answer, so a remote has no state: Irori does not know whether the TV is on.

- **Every type of remote except "Others"** has the buttons SwitchBot documents: On and Off, and for a
  TV, for example, the volume and the channel. An air conditioner has only On and Off for now.
- **Buttons you added in the SwitchBot app** are not in SwitchBot's list. Enter their names, exactly
  as in the app, in `remote_buttons`. A remote of the type "Others" has only these.
- **A press is sent once.** When SwitchBot reports an error, Irori does not try again, because a
  second press could undo the first.

## Settings

```toml
[switchbot]
# Manual setup, not needed when you sign in, and ignored while you are signed in. In the SwitchBot
# app: Profile → Preferences → About, tap App Version ten times, then Developer Options. Both are
# secrets: kept in secrets.toml and never shown again.
token = "…"
secret = "…"
# Irori's share of the account's 10 000 calls a day (100–10 000). Default 5 000.
daily_calls = 5000
# Read nearby devices over Bluetooth. Default on.
bluetooth = true
# Which Bluetooth adapter, counting from 0, when the machine has more than one. Default 0.
bluetooth_adapter = 0
# Also hear devices through the ESPHome Bluetooth proxies named in the ESPHome extension's
# settings. Works with `bluetooth` off, on a machine with no adapter of its own. Default on.
bluetooth_proxies = true
# Manual setup too: the locks' Bluetooth keys, MAC address = "key ID:encryption key". Secret. The
# keys of a sign-in are used first.
lock_keys = { "AA:BB:CC:DD:EE:FF" = "5a:…" }
# Buttons added to infrared remotes in the SwitchBot app, by the remote's name.
remote_buttons = { "Shelf lights" = ["Warm", "Cool"] }
# Where Irori is on the internet, to receive SwitchBot's events. Default: not used.
webhook_address = "https://home.example.com"
```

Give both the token and the secret key, or neither. Without them and without signing in, devices are
found over Bluetooth only.

## Sharing the account

SwitchBot allows 10 000 calls a day for the whole account, and Home Assistant or any other app
using the same token spends from them too. `daily_calls` is Irori's share; 10% of it is kept back
for commands.

SwitchBot answers "Unauthorized" both for a wrong token and for a day whose calls are used up. A
token that worked earlier the same UTC day and is then refused is taken as the day being used up:
the extension says so, stops calling, and starts again after midnight UTC. Only a token that
hasn't worked today is reported as wrong. A wrong token is tried again after an hour.

## Not yet

- Commands over Bluetooth for shades, blind tilts, humidifiers, plugs and relays, and through ESPHome
  Bluetooth proxies.
- An air conditioner's temperature, mode and fan, and setting a TV's channel by its number.
