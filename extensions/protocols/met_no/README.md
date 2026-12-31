# irori-protocol-met-no

The weather at the home and its forecast, from [MET Norway](https://www.met.no/en)'s
[Locationforecast](https://api.met.no/weatherapi/locationforecast/2.0/documentation), which covers
the whole earth and needs no account or key.

It is written from MET Norway's published documentation and tested against a stand-in on the test
machine. It was tried once against the real service, on 26 December 2026 for Oslo: the weather and
the totals of both days matched the service's own answer.

## What it shows

One device, "Weather forecast", with:

| Entity | Kind | What it is |
|---|---|---|
| Weather | `weather` | The forecast for the current hour: condition, temperature, humidity, pressure, wind, clouds, and dew point, gusts, "feels like" and UV index where MET Norway gives them |
| Rain today, Rain tomorrow | `sensor`, mm | Expected precipitation for the whole day. Snow counts as the water it melts to |
| High today, High tomorrow | `sensor`, °C | The highest temperature of the day |
| Low today, Low tomorrow | `sensor`, °C | The lowest temperature of the day |

- **A day is the home's own**, midnight to midnight in the home's time zone. At midnight, tomorrow
  becomes today without a new forecast.
- **"Today" is the whole day.** MET Norway's forecast starts at the current hour, so the hours that
  have passed are kept from earlier forecasts. On the day the extension is installed, or after
  Irori was off for hours, the hours it has no forecast for are left out.
- **A day the forecast doesn't cover to its end is unknown**, never a partial total.
- The UV index is the one for a clear sky.

## Setting it up

Set the home's location in Settings, under Location and time zone. Until then the extension says so
and asks nothing. One setting is optional:

```toml
# extensions/met_no.toml
altitude = 90   # metres above sea level; more accurate temperatures in hilly terrain
```

Changing the altitude asks for a new forecast and keeps the hours of today that have passed.

## What leaves the home

The home's coordinates rounded to two decimals (about 1 km), the altitude if set, and the
extension's name with Irori's version, over HTTPS to `api.met.no`. MET Norway keeps the internet address and
the coordinates of requests in its logs. The coordinates are never written to Irori's log or shown
in an error.

A redirect to any server other than `api.met.no` is not followed.

The extension gets the location through the `registry:read` permission. The core's answer also lists
the home's entities; the extension keeps only the location and the time zone, and drops the rest.

## Keeping to MET Norway's terms

[Terms of service](https://api.met.no/doc/TermsOfService):

- **After an answer, no request for three hours**, and never before the last answer's `Expires`, with a random
  delay of up to 15 minutes. The forecast is kept across restarts, so a restart doesn't ask again.
- `If-Modified-Since` is sent, so an unchanged forecast isn't downloaded again. Compressed answers
  are accepted.
- The user agent is `irori-met-no/<Irori's version> github.com/irori-org/irori_os`, so MET Norway
  can reach Irori's developers. It is the same for every home.
- After a failure it waits 10 minutes, then 20, 40, up to three hours; three hours at once when it is
  refused (403) or limited (429), even if the location or the altitude is changed meanwhile.
- A version of the service about to be retired (HTTP 203) is logged as a warning.

A forecast is shown for up to 24 hours after MET Norway last confirmed it. After that the device is
unavailable.

Weather data from MET Norway, licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Irori adds it up into days and converts
wind speeds to km/h. Irori is not affiliated with MET Norway.

## Trying it without the real service

A debug build takes a stand-in on this machine: `IRORI_MET_NO_BASE=http://127.0.0.1:<port>/…`.

## Left out

- The hourly forecast and days after tomorrow, chance of rain, and weather warnings.
