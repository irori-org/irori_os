# irori-protocol-tesla

Tesla cars and Powerwall or solar sites, through Tesla's Fleet API, with what the API costs kept
in view. Tesla bills every call to the developer account (reads, commands and wakes, at
different prices) against a monthly credit; this extension counts what it spends, paces its
reading so the month ends inside an allowance you set, and shows the month on the **Tesla
account** device.

Commands to cars are signed in Rust with Tesla's vehicle command protocol, so there's no proxy
or helper program to run. Readings and commands all go through Tesla's servers: nothing talks to
the car or the Powerwall on the home network.

## Setting it up

You need a Tesla account with a car or an energy site, and a website you control that can serve
one file over HTTPS (any static host will do). Tesla reads Irori's public key from it.

Put the website online before you make the app: an empty page is enough. Its name must not contain
"tesla". Tesla refuses such a name, and a website it cannot reach yet; for a new website, wait some
minutes and try again.

Install **Tesla** from Extensions and press **Set it up**. The whole setup is in that window, one
step after the other:

1. **Connect your Tesla app.** Make an app at
   [developer.tesla.com](https://developer.tesla.com), then enter its Client ID, its Client Secret
   and your website, and save. The step says which values Tesla's form needs:
   - **Allowed Origin:** `https://home.example.com`, your website.
   - **Allowed Redirect URI:** `https://home.example.com/irori/tesla`. The page does not have to
     exist.
   - **Access:** vehicle data, location, commands and charging commands, and energy data and
     commands.
   - Set up billing if Tesla asks. Each account gets a monthly credit ($10 in the US).
2. **Put Irori's key on your website.** Copy the key into a file at
   `https://{domain}/.well-known/appspecific/com.tesla.3p.public-key.pem`, then press **Check the
   key**. Irori registers the app with Tesla, in North America and Europe, and compares the keys.
   When the website has the right key already, this step is done on its own.
3. **Sign in to Tesla.** Open Tesla's sign-in page and allow the access. Tesla then opens a page
   of your website, which is empty or shows a 404 error: that means it worked. Paste its address
   into the same step.
4. **Approve Irori's key on your car.** Open the link on the phone that has the Tesla app and
   approve the key, then press **I approved the key**. Until then Irori reads the car but cannot
   send it commands. This step is left out when there is no such car.

The window then lists the cars and energy sites it found, with a button to add them to the home.

As a file, the settings are:

```toml
[tesla]
client_id = "…"
client_secret = "…"          # a secret: kept in secrets.toml, never shown again
domain = "home.example.com" # the app's Allowed Origin, where Tesla finds the public key
# private_key = "…"          # only if this developer app already has a key
# redirect_uri = "https://home.example.com/irori/tesla"   # Advanced; must be an Allowed Redirect URI
```

**To sign in with another account,** press **Sign out of Tesla** in the extension's settings. The
app, its key and the devices stay.

**Already have a developer app?** If another program uses one, you can share it: enter its
Client ID, secret and domain, add the redirect address above, and paste its private key. The
website and the car already have that key, so steps 2 and 4 are skipped.

Setup never waits on a car: a sleeping car is listed, shown as asleep, and read when it wakes.

## Reading

- **Which cars are awake** is checked with one call for all of them. A car is read when it
  wakes, then as often as the plan allows while it's charging, driving or warming up, and
  otherwise every few hours, so it can fall back asleep.
- **A sleeping car is never read, and never woken to be read.** A read would be billed and
  answer "asleep"; a wake costs ten times a read and drains the battery. What it said last stays
  on show.
- **What a car said last is kept** between runs, so the entities have values at start.
- **Energy sites**: power flows on the plan's gap, the day's totals every few of those, settings when the account is listed. A site with no battery and no
  solar (a Wall Connector alone) is skipped.
- **One car Tesla refuses** (a car that doesn't allow it, say) gets its own line in the health,
  and the others carry on.
- **Refresh** on a car reads it now, and its name says what that costs ("Refresh (≈$0.002)").
  On a sleeping car it shows what Tesla last heard instead, and wakes nothing.
- **Wake** wakes it (≈$0.02), then reads it once it's up.

### Polling

A select on the **Tesla account** device:

| Mode | Reads |
|---|---|
| Off | Nothing on its own: only Refresh and commands |
| Saving | A car only while charging or driving, every 10 minutes |
| Balanced (default) | As often as the allowance allows, from every 2 minutes |
| Responsive | From every minute while a car is doing something |

Every mode stays inside the allowance: the gaps stretch as the month's money runs low, to at most
6 hours. With nothing left for reading, cars and sites are read only on Refresh; commands still go
out.

## Commands

**Cars:** lock, climate (on and off, temperature, and keep, dog and camp modes), vent or close
the windows, trunk, frunk, charge port, start and stop charging, charge limit and current,
defrost, sentry mode, steering wheel and seat heaters, honk and flash.
**Energy sites:** backup reserve, operation mode, storm watch.

- **A sleeping car is woken once** ($0.02), and the command tried again every few seconds until
  it lands, which costs a command's price a try. Every command waiting for the same car shares
  the wake, and a car slow to wake isn't woken again while the command is still trying. A command may take up to 80 seconds this way, inside the 90 the core waits.
- **A command is sent again only when the car surely didn't act on it**: it was asleep, or turned
  the message away unread. Commands that would undo themselves or repeat (opening the trunk or frunk, honk, flash) are never sent twice. When Tesla doesn't answer, the
  error says the command may or may not have reached the car.
- **No read follows a command.** The entity shows the new state at once, credited to the call
  that asked, and the next read puts it right if the car disagrees.
- **The trunk and frunk open with a toggle** (as in Tesla's own library), so it's sent only to one
  known to be shut by a reading from the last two minutes. Otherwise the car is read first
  (≈$0.002, once it's awake for the command anyway): another app or a hand may have opened it
  since. When such a command fails or Tesla doesn't answer, Irori forgets whether it's open, so
  the next one looks first.

Commands are signed (HMAC, not encrypted: Tesla's servers read them to check them against the
sign-in). Irori keeps a session with each of the car's two computers. The car's key is trusted
the first time it's seen and held to while Irori runs. The signing follows
[teslamotors/vehicle-command](https://github.com/teslamotors/vehicle-command) (Apache-2.0); its
protobuf messages are written out by hand in `src/signed/proto.rs`.

## What it costs

Tesla bills **every answer below 500, including "asleep" (408) and "slow down" (429)**, and has
no API that says what an account has spent. So the extension keeps its own meter: every call it
makes, by car or site and by kind (read, command, wake). The extension's log says why each billed
call was made (the schedule, Refresh, a command and who asked for it, a wake for a command,
setup) and what it cost. Before a call leaves it waits for room under
Tesla's per-car limits (60 reads, 30 commands and 3 wakes a minute), so it never pays to be told
to slow down.

The **Tesla account** device shows the month: Irori's spend, the whole account's (once the
dashboard figure is in), the projected end of month, and what's left of the allowance. Its
controls are the polling mode and the **monthly allowance**. Like any device's controls, anyone
who may control the device can change them: an owner, and a regular user who has its room, or the
whole home if it's in none. Put the device in a room only the owners have to keep them to owners.

Prices default to Tesla's in US dollars; the settings' **Billing** group takes another currency
and Tesla's rates for it. Which endpoints are billed as what follows Tesla's docs where they
could be read; the rest are counted as reads, so the meter errs high.

### Sharing the credit with other apps

Every app on the developer account spends from the same monthly credit, and Tesla tells no app
what the others spent. Now and then, read what the account spent this month off Tesla's developer
dashboard, and enter it as **Spent this month, from Tesla's dashboard** on the **Tesla account**
device. Irori takes what is beyond its own count as the other apps', works out what they spend a
day, and leaves room for them to the month's end. With no other app, leave it empty.

The allowance is for the whole account, every app on it included. If another program signs
commands with the same key, its commands move the car's counter: the car turns Irori's next one
away with a fresh session, which Irori checks and takes, and sends the command again.

When Tesla suspends the API because the billing limit is reached, the health says so, where to
raise the limit, and when readings resume: it's never shown as a sign-in problem.

## Not yet

- Streaming (Fleet Telemetry), so an awake car's changes arrive without reads.
- Cars that take only Tesla's older, unsigned commands (Model S and X from before 2021) are read
  but not commanded.
- The Wall Connector.
