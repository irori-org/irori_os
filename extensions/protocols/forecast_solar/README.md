# irori-protocol-forecast-solar

How much energy the home's solar panels are expected to make today and tomorrow, from the public
API of [Forecast.Solar](https://forecast.solar/ "The restful API for solar production forecast data"),
which needs no account or key.

It is written from Forecast.Solar's [published documentation](https://doc.forecast.solar/api) and
tested against a stand-in on the test machine. **No forecast has been received from the real service
yet**: when it was tried, on 26 December 2026, its solar database (PVGIS) was out of service for new
locations.

## What it shows

One device, "Solar forecast", with two sensors in kWh: **Solar energy today** and **Solar energy
tomorrow**. Each is the whole day's expected production, all arrays together, in the home's time
zone. A day missing from the forecast of any array is unknown, never a partial total. At midnight,
tomorrow becomes today; the new tomorrow is known from the next request.

## Setting it up

Set the home's location in Settings, under Location and time zone, then describe the panels:

```toml
# extensions/forecast_solar.toml
tilt = 35          # degrees from the ground: 0 is flat, 90 is vertical
direction = 180    # where they face: 0 north, 90 east, 180 south, 270 west
peak_power = 5.2   # kWp

# Optional: a second array that faces another way
second_tilt = 35
second_direction = 270
second_peak_power = 2.4
```

The direction is a compass direction, as in Home Assistant. Forecast.Solar's own API counts from
south; the extension converts it.

## Requests

- **Each array is asked for once an hour**, plus a random delay of up to 5 minutes. The public API
  allows 12 requests an hour from one internet address, and other software in the home that uses it,
  such as Home Assistant, counts towards the same limit.
- The answers are kept across restarts, so a restart doesn't ask again.
- **At the limit (429)** it waits until the time Forecast.Solar gives, and at least 30 minutes.
- When Forecast.Solar doesn't accept the location or the panels, or has no solar data for the
  location, which can be temporary, it is asked again after six hours, or as soon as either
  changes. After any other failure it waits 30 minutes, then longer, up to six hours.
- A forecast is shown for up to 24 hours. After that the device is unavailable.

## What leaves the home

The home's coordinates rounded to two decimals (about 1 km), the tilt, direction and peak power of
each array, and the extension's name with Irori's version, over HTTPS to `api.forecast.solar`. The
coordinates are never written to Irori's log or shown in an error.

A redirect to any server other than `api.forecast.solar` is not followed.

The extension gets the location through the `registry:read` permission. The core's answer also lists
the home's entities; the extension keeps only the location and the time zone, and drops the rest.

## Trying it without the real service

A debug build takes a stand-in on this machine: `IRORI_FORECAST_SOLAR_BASE=http://127.0.0.1:<port>`.

## Left out

- **An API key** for a paid Forecast.Solar account, which gives more days and more requests.
- Power by the hour, energy left today, shading (`horizon`, `damping`), the inverter's limit, and
  correcting the forecast with what the panels have really made.
- More than two arrays.
