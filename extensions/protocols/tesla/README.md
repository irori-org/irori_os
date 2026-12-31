# irori-protocol-tesla

Reads and controls Tesla cars and energy sites (Powerwall, solar) through Tesla's Fleet API.

- All data and commands go through Tesla's servers. Irori does not connect to the car or the
  Powerwall on the home network.
- Tesla bills each call to your developer account, against a monthly credit. Irori counts the
  calls and limits its reads to a monthly allowance that you set. The **Tesla account** device
  shows the cost.
- Irori signs the commands itself. No proxy or helper program is necessary.

## Setup

You need a Tesla account and a website that you control. The website must use HTTPS. Its address
must not contain "tesla". Put the website online first. An empty page is sufficient.

The website can be the public address of your Irori, for example through a
[Cloudflare Tunnel](../../../docs/remote-access.md). Irori can then publish its key. If Cloudflare
Access protects the address, let `/.well-known/appspecific/` through without a sign-in.

Install **Tesla** from Extensions and press **Set it up**. The window shows one step at a time:

1. **Connect your Tesla app.** Create an app at
   [developer.tesla.com](https://developer.tesla.com) with these values:
   - **Allowed Origin:** your website, for example `https://home.example.com`.
   - **Allowed Redirect URI:** `https://my.irori-os.com/irori/tesla`. This
     [page](../../../return-page/README.md) sends you back to your Irori after you sign in.
   - **Permissions:** all vehicle and energy permissions.

   Then enter the Client ID, the Client Secret and the domain in Irori, and save. If Tesla does not
   accept a new website, wait some minutes and try again.
2. **Prove to Tesla that you own your domain.** Tesla must read Irori's public key at
   `https://{domain}/.well-known/appspecific/com.tesla.3p.public-key.pem`. Select one of two ways:
   - **Publish key.** Irori shows the key at that address. This is possible only if the domain opens
     your Irori from the internet. Irori checks this every 30 seconds.
   - **I will do it.** Save the key as a file at that address, then press **Check the key**.

   A public key is safe to share. The private key stays in Irori. Irori then registers the app with
   Tesla in North America and Europe, and makes sure that Tesla has the correct key.
3. **Sign in to Tesla.** Open the sign-in page and allow all access. Tesla then opens a page that
   shows the address of your Irori. Press **Continue**, and Irori completes the sign-in. Sign in to
   Irori there if it asks. If the address is not correct, press **Change** first. If the
   page does not send you back, open **The page did not open Irori?** in step 3 and paste the full
   address of the page.
4. **Approve Irori's key on your car.** Scan the QR code with the phone that has the Tesla app and
   approve the key. Then press **I approved the key**. Before this step, Irori can read the car but
   cannot send commands. Irori shows this step only if a car does not have the key. To do it at
   another time, press **Set up later**. To continue, open the extension's settings and press
   **Set up now**.

The window then shows the cars and energy sites, and a button that adds them to the home. A car
that is asleep does not stop the setup.

**To use a different account,** press **Sign out of Tesla** in the extension's settings. The app,
its key and the devices stay.

**To use the Tesla app of another program,** enter its Client ID, Client Secret and domain, and
paste its private key. Add the Allowed Redirect URI above to the app. Steps 2 and 4 are then not
necessary.

**If you uninstall the extension,** Irori keeps its private key, because your website and your cars
trust it. After you install the extension again, sign in again. Steps 2 and 4 are not necessary. To
delete the key too, select that in the uninstall window. After the next install, do steps 2 and 4
again.

The settings as a file:

```toml
[tesla]
client_id = "…"
client_secret = "…"          # a secret: Irori keeps it in secrets.toml
domain = "home.example.com"
# private_key = "…"          # only if another program uses the same Tesla app
# redirect_uri = "https://home.example.com/irori/tesla"  # only to use a page of your own
```

## Reads

- **Cars.** One call checks which cars are awake. Irori reads a car when it wakes, then frequently
  while it charges, drives or heats, and every few hours at other times. The car can then go back
  to sleep.
- **A car that is asleep.** Irori does not read it and does not wake it for a read. The entities
  keep their last values, also after a restart.
- **Energy sites.** Irori skips a site that has no battery and no solar.
- **Refresh** reads the car immediately. The button shows the cost. If the car is asleep, Irori
  gets the last data that Tesla has.
- **Wake** wakes the car (approximately $0.02), then reads it.

If Tesla refuses one car, the extension's status names it. The other cars continue to work.

### Polling

The **Tesla account** device has a select for the polling mode:

| Mode | Reads |
|---|---|
| Off | Only on Refresh |
| Saving | A car only while it charges or drives, every 10 minutes |
| Balanced (default) | As the allowance permits, at most every 2 minutes |
| Responsive | At most every minute while a car is in use |

All modes stay in the allowance. When less money is left, the time between reads increases, to a
maximum of 6 hours. When no money is left, Irori reads only on Refresh. Commands continue to work.

## Commands

**Cars:** lock, climate (on, off, temperature, and keep, dog and camp modes), windows, trunk,
frunk, charge port, charging, charge limit, charge current, defrost, sentry mode, steering wheel
and seat heaters, honk, flash.
**Energy sites:** backup reserve, operation mode, storm watch.

- **A car that is asleep** is woken one time ($0.02). Irori then sends the command again every few
  seconds until the car accepts it. Each try has the cost of a command. Commands for the same car
  share the wake. A command can take 80 seconds. The core waits 90 seconds.
- **Irori sends a command again only if the car did not do it:** the car was asleep, or it refused
  the message. Irori never sends the trunk, frunk, honk and flash commands two times. If Tesla does
  not answer, the error says that Irori does not know if the car received the command.
- **No read follows a command.** The entity shows the new state immediately. The next read corrects
  it if necessary.
- **The trunk and the frunk** have only a toggle command. Irori sends it only if a reading from the
  last two minutes shows that they are closed. If not, Irori reads the car first (approximately
  $0.002).

The commands are signed with HMAC and are not encrypted. Irori keeps a session with each of the two
computers in the car. It trusts the car's key at the first contact, and refuses a different key
until Irori restarts. The code follows
[teslamotors/vehicle-command](https://github.com/teslamotors/vehicle-command) (Apache-2.0). Its
protobuf messages are in `src/signed/proto.rs`.

## Cost

Tesla bills **each answer below 500, including "asleep" (408) and "slow down" (429)**. No Tesla API
gives the cost, so Irori counts each call. The extension's log shows the reason and the cost of each
billed call. Irori also stays below Tesla's limits for each car: 60 reads, 30 commands and 3 wakes
each minute.

The **Tesla account** device shows the cost of this month, the projected cost and what is left of
the allowance. It has controls for the polling mode and the **monthly allowance**. Each person who
can control the device can change them. To limit this to owners, put the device in a room that only
owners have.

The default prices are Tesla's prices in US dollars. For a different currency, change the **Billing**
settings. If Tesla's documentation does not give a price for a call, Irori counts it as a read.

### Other apps on the same account

All apps on the developer account use the same monthly credit, and Tesla does not tell an app what
the others use. If you have other apps, enter the amount from Tesla's developer dashboard in **Spent
this month, from Tesla's dashboard** on the **Tesla account** device. Do this again from time to
time. Irori calculates what the other apps use each day, and keeps credit for them. If you have no
other app, leave it empty.

The allowance is for the full account. Another program can use the same key: Irori then starts a
new session with the car when necessary, and sends the command again.

When the account is at its billing limit, the extension's status says how to increase the limit and
when the readings start again.

## Not available

- Streaming (Fleet Telemetry).
- Commands to cars that accept only the older, unsigned commands (Model S and X from before 2021).
  Irori reads these cars.
- The Wall Connector.
