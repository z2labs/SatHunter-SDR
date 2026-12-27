# Google Play release checklist

## Builds

CI builds both flavours from one source on every run:

| Flavour | File | Updates | Lab link PIN |
|---|---|---|---|
| `github` | `SatHunterSDR.apk` (GitHub releases) | updates itself from the GitHub releases | fixed default (1027) |
| `play` | `SatHunterSDR-play.aab` (upload to Play Console) | through Google Play only | random each time unless set |

In both, the lab link is off until "Lab testing mode" is ticked in Settings; until then nothing listens on the network.

The `play` manifest has no `REQUEST_INSTALL_PACKAGES`, `UPDATE_PACKAGES_WITHOUT_USER_ACTION` or
`SYSTEM_ALERT_WINDOW` (Play forbids an app updating itself outside Play); CI fails if one appears. Both
target API 36 (required for new apps and updates since 2026-08-31). The Settings -> About ->
"Open-source licences" page is generated in CI by `tools/make_licenses.py`.

The `.aab` is signed with the release key; in Play Console enrol in **Play App Signing** and register this
key as the **upload key** (Google then holds the app signing key). Keep the GitHub APK signed with the
release key as before; the two builds are separate installs only if their signatures differ, so a phone
moves from the GitHub APK to Play by uninstalling first.

## Play Console

- Account: organisation (RF Sparkling Kft.) needs a D-U-N-S number; a personal account created after
  2023-11-13 must first run a closed test with at least 12 testers opted in for 14 days in a row.
- App name: **SatHunterSDR**. Package: `io.z2labs.sathunter` (cannot change after the first upload).
- Category: Tools (or Communication). Tags: ham radio, SDR, satellite.
- Privacy policy URL: https://github.com/z2labs/SatHunter-SDR/blob/main/docs/PRIVACY.md
- Data safety: no data collected, no data shared. Location is used on the device only (the form treats
  data that never leaves the device as not collected). Data in transit: HTTPS for SatNOGS and CelesTrak.
  From the version with "Share with SatNOGS" on (opt-in): declare **approximate location** (middle of a 2 x 1 degree
  square) and **user ID** (callsign or station name typed in) as collected and shared, optional, for app functionality,
  encrypted in transit.
- Permissions to explain: location (ground station position for pass prediction and Doppler; foreground
  only), USB host (the SDR receiver), internet (satellite data).
- Content rating questionnaire: utility, no user-generated content shared with others, no ads.
- Target audience: 18+ (or 13+), not designed for children.
- Store listing: short description, full description, icon 512x512, feature graphic 1024x500, at least
  2 phone screenshots (receiver with waterfall, pass list, map, decoded SSTV/APRS).

## Licences

SatHunterSDR is GPL-3.0-or-later; every Play release must have its source tagged on GitHub (the CI
release tag). Bundled code: Rust crates (MIT / Apache-2.0 / BSD / MPL-2.0 for rtl-sdr-rs, all compatible),
Luau (MIT), AndroidX and Kotlin (Apache-2.0). Data: SatNOGS DB (CC BY-SA 4.0, credited in About),
CelesTrak, Natural Earth (public domain).

## Store listing (English)

Plain text: the Play Store shows no Markdown or tables, so the checklist style of the README is done
with ✅ / 🔜 at the start of the lines. Full description max 4000 characters; no emoji in the title.

**Short description (80 chars max):**
Track and decode amateur satellites: RTL-SDR, HackRF, ESP32, Doppler, APRS

**Full description:**
SatHunterSDR turns an Android phone and a USB SDR receiver into a satellite ground station. Tap a satellite: the app tunes, follows the Doppler shift and sets the demodulator and decoder from the SatNOGS data.

WHAT IT DOES
✅ Pass prediction for amateur satellites and CubeSats (SatNOGS DB, CelesTrak)
✅ Only satellites the SatNOGS stations really hear, with a health score: beginners don't chase dead satellites
✅ Look angles, radar view, world map and a compass pointer to aim the antenna
✅ Automatic Doppler tracking during the pass
✅ Spectrum and waterfall; NFM, WFM, AM, USB, LSB and CW
✅ Decoders: CW, APRS / AX.25 AFSK 1200, G3RUH FSK / GFSK / GMSK at 1200-9600 bd (and other rates), SSTV (Robot 36, PD120 and more)
✅ The decoder and its bit rate are chosen from the satellite's SatNOGS downlink
✅ Field test button: logs a whole pass (frequency, Doppler, look angles, level, every frame), records the channel IQ and screenshots, and saves one zip to share
✅ IQ recording (WAV, opens in SDR++)
✅ Works offline once the satellite data is downloaded
✅ Free and open source (GPL-3.0), no ads, no tracking

TESTED RECEIVERS (measured in the lab, reports on GitHub)
✅ RTL-SDR Blog V3 (+ LNA): sensitivity, CW / 9k6 / APRS / SSTV decoding, three overnight runs, real satellites
✅ HackRF One: 2.4 GHz decoding (CW, APRS, FSK 1k0-9k6), one overnight run
✅ ESP32-C5: 2.4 and 5 GHz narrowband I/Q, CW and 9k6 decoding, two overnight runs
✅ ESP32-C6: CW and 9k6 over the air
🔜 ESP32-S3 and ESP32-S31 measurements
🔜 HackRF One below 2 GHz, field passes

NEEDS
A phone with USB OTG and an RTL-SDR (R820T / R828D), a HackRF One or an ESP32 board with the ESP-SDR firmware (the app can install it). A 70 cm / 2 m antenna; an LNA is recommended.

Source code, measurement reports and the full test table: github.com/z2labs/SatHunter-SDR
