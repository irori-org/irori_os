# Irori for Android

A small app that shows Irori's own page full screen, from your home network or from outside. The
page comes from your Irori, so the app always matches its version. The reasons for this design are
in [#275](https://github.com/irori-org/irori_os/issues/275).

There is no public download yet: build it and install it over USB.

## Install it on your phone

You need a JDK (17 or later) and the
[Android SDK command-line tools](https://developer.android.com/studio#command-line-tools-only), with
`ANDROID_HOME` set to the SDK's directory. The first build downloads the SDK packages it needs, if
you have accepted the SDK's licence.

1. On the phone, turn on developer options and USB debugging, and connect the phone.
2. Run:

   ```sh
   cd android
   ./gradlew installDebug
   ```

Each installation replaces the previous one and keeps your addresses and sign-ins. A test build made
on another computer has another key: uninstall the app first.

This is a test build. Someone with your unlocked phone and a USB cable can inspect its page, so turn
off USB debugging when you don't need it.

## Set it up

Irori needs an owner with a password. The app connects over https only. Irori answers it on the same
port as http; one older than that must run with `--tls`.

The quickest way is the QR code:

1. In Irori on another screen, open **Settings → Phone app** and select **Show QR code**. Check the
   addresses beside it, and correct them if the phone reaches Irori another way.
2. In the app, select **Scan QR code**, check the addresses it shows, and select **Connect**.

The code holds both addresses, the fingerprint of the home certificate and a sign-in code, so there
is nothing to type or compare. You are signed in at both addresses, as the person who made the code.
If Irori does not answer at the outside address, the app saves that address and you sign in there
once yourself.
**Do not share it:** until it is used, or for five minutes, anyone who scans it is signed in as you.
If somebody else saw it, select **Cancel code**.

The app saves nothing from a code until Irori accepts it. If the code has expired or was already
used, create a new one. If it would replace the certificate of a home address that is already saved,
the app warns you first. The app reads the code on the phone itself and keeps no picture.

If the outside address has a sign-in page of its own in front of it, such as Cloudflare Access, scan
the code at home. If both addresses have the same name with different ports, enter one of them
yourself.

You can also enter the addresses yourself:

- **Home address:** Irori on your home network, for example `192.168.1.20:8480`. Save it while the
  phone is at home. Irori makes its own certificate, so the app shows its fingerprint and asks you
  once. To compare it, run this on the Irori machine, in the data directory:

  ```sh
  openssl x509 -in tls/cert.pem -noout -fingerprint -sha256
  ```

- **Outside address:** Irori from the internet, for example through a Cloudflare Tunnel. Its
  certificate must be one that phones trust.

One address is enough. If you enter them, you sign in once at each, and again when you change the home
address or its certificate. To change them later, hold the
app's icon and select **Change addresses**. You can do that away from home too: a home address that
is already saved does not have to answer.

## Which address it uses

- When it starts, the app uses the home address if your Irori answers there within three seconds, and
  the outside address if not.
- When the network changes, or you come back to the app, it moves to the outside address if the home
  address stopped answering and the outside address works. It stays on the same page. If neither
  works, it leaves the page as it is and tries again.
- Phones often join Wi-Fi a moment after you open the app. So in the first minute after it starts, or
  after you return from more than five minutes away, it moves to the home address as soon as that
  answers. It stops doing so at your first touch, because loading the page again loses what you were
  typing.

If your Wi-Fi loses its internet connection, Android may send the app's traffic over mobile data. The
home address then does not answer until you turn mobile data off.

## How your sign-in is protected

- The app connects to the home address only if it sees the certificate you accepted. The same address
  on another network can be a different machine: the app sends that machine nothing. If a scanned
  code and the certificate disagree, the app does not offer to accept the certificate.
- The page has no way to call the app. Extensions draw their pages in frames inside Irori's page, and
  a way in would be open to them too.
- Only Irori's own page can use the microphone, and Android asks you first.
- Android does not back up the app's data. When you change an address or accept a new certificate, the
  app forgets its sign-ins.

## Work on it

```sh
./gradlew build     # both builds, the tests and lint, as CI does
```

To test against a stand-in for the tunnel, install the `standin` build (`./gradlew installStandin`).
It also trusts certificates that you install on the device, so do not use it on your own phone. The
other builds do not trust them. Nothing signs a release yet.
